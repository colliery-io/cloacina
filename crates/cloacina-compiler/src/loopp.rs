/*
 *  Copyright 2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! The main build loop. It claims a row, builds it with a heartbeat, and
//! marks it as success or failed. A sweeper tick resets each row with a stale
//! heartbeat.

use std::sync::Arc;

use anyhow::Result;
use cloacina::dal::PackageBlobStore;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::config::CompilerConfig;

/// What a build that passes `--build-timeout-s` does to its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnTimeout {
    /// The claim loop: the row stays `building`, and the stale-build sweeper
    /// sets it back to `pending` (CLOACINA-T-0573).
    LeaveForSweeper,
    /// `--build-id` (CLOACINA-T-1408): no sweeper runs for a build Job, so
    /// the compiler writes `failed` and the reason to the row.
    MarkFailed,
}

/// The reason that the compiler writes on a row when its build passes the
/// time limit.
pub(crate) fn timed_out_reason(elapsed: std::time::Duration) -> String {
    format!("the build timed out after {} s", elapsed.as_secs())
}

/// Run one build, with a heartbeat task next to it. The heartbeat keeps
/// `build_claimed_at` fresh, so the sweeper does not reset the row. The
/// function stops the heartbeat when the build ends, with success or
/// failure. This occurs before the last mark_build_* UPDATE. So a late
/// heartbeat cannot write over the final state.
///
/// It returns an error when it cannot write the result to the row. The claim
/// loop logs the error. `--build-id` ends with exit 1.
// Cognitive complexity 59 (limit 25), 10 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn run_build_with_heartbeat(
    registry: Arc<WorkflowRegistryImpl<PackageBlobStore>>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
    on_timeout: OnTimeout,
) -> Result<(), cloacina::registry::RegistryError> {
    let heartbeat_cancel = CancellationToken::new();
    let hb_token = heartbeat_cancel.clone();
    let hb_interval = config.heartbeat_interval;
    let hb_registry = Arc::clone(&registry);
    let heartbeat = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(hb_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Skip the immediate tick — claim_next_build already set a fresh
        // build_claimed_at moments ago.
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = hb_token.cancelled() => return,
                _ = ticker.tick() => {
                    if let Err(e) = hb_registry.heartbeat_build(package_id).await {
                        warn!(%e, %package_id, "heartbeat update failed");
                        metrics::counter!("cloacina_compiler_heartbeat_failures_total")
                            .increment(1);
                    }
                }
            }
        }
    });

    let build_started = std::time::Instant::now();
    let outcome = crate::build::execute_build(&registry, package_id, config).await;
    metrics::histogram!("cloacina_compiler_build_duration_seconds")
        .record(build_started.elapsed().as_secs_f64());

    heartbeat_cancel.cancel();
    let _ = heartbeat.await;

    match outcome {
        crate::build::BuildOutcome::Success {
            artifact,
            task_docs,
            declared_params,
            declared_surfaces,
            document,
        } => {
            // CLOACINA-T-1074: the compiler does not open the library. The
            // describe child read its metadata; the document is stored with
            // the build, and the row's `metadata` is filled from it.
            let Some(document) = document else {
                metrics::counter!(
                    "cloacina_compiler_builds_total",
                    "status" => "failed",
                )
                .increment(1);
                warn!(%package_id, "build gave no metadata document");
                return registry
                    .mark_build_failed(package_id, "the build gave no metadata document")
                    .await;
            };
            metrics::counter!(
                "cloacina_compiler_builds_total",
                "status" => "ok",
            )
            .increment(1);
            // CLOACINA-T-0752: carry compiler-parsed per-task docs into the
            // persisted metadata alongside the compiled artifact.
            // CLOACINA-T-0760: also carry source-parsed declared params (the
            // Python parity path — Rust gets them from the FFI instead).
            let stored = registry
                .mark_build_success_described(
                    package_id,
                    artifact,
                    &document,
                    task_docs,
                    declared_params,
                    declared_surfaces,
                )
                .await;
            match stored {
                Ok(()) => {
                    info!(%package_id, "build succeeded");
                    Ok(())
                }
                // CLOACINA-T-1781: a revoke during the build. A new try ends
                // the same way.
                Err(cloacina::registry::RegistryError::AuthorRefused { reason, .. }) => {
                    warn!(%package_id, %reason, "the build is not stored");
                    registry.mark_build_failed(package_id, &reason).await
                }
                Err(e) => Err(e),
            }
        }
        crate::build::BuildOutcome::Failed(err) => {
            metrics::counter!(
                "cloacina_compiler_builds_total",
                "status" => "failed",
            )
            .increment(1);
            warn!(%package_id, "build failed");
            // CLOACINA-T-1085: the one rebuild the in-process path asked for
            // still has another interface. The row goes back to its library,
            // in service, marked as needing a new publish. A new upload of
            // another interface fails as any build does.
            if cloacina::registry::plugin_interface::is_stale_artifact_error(&err) {
                use cloacina::registry::plugin_interface::{
                    built_for_of_error, stale_rebuild_reason,
                };
                let built_for = built_for_of_error(&err);
                let reason = stale_rebuild_reason(built_for, &err);
                match registry
                    .end_interface_rebuild(package_id, built_for, &reason)
                    .await
                {
                    Ok(true) => {
                        warn!(%package_id, %reason, "a package needs a new publish");
                        return Ok(());
                    }
                    Ok(false) => {}
                    Err(e) => warn!(%e, %package_id, "end_interface_rebuild failed"),
                }
            }
            registry.mark_build_failed(package_id, &err).await
        }
        crate::build::BuildOutcome::TimedOut { elapsed } => {
            metrics::counter!(
                "cloacina_compiler_builds_total",
                "status" => "timed_out",
            )
            .increment(1);
            match on_timeout {
                // CLOACINA-T-0573: heartbeat was cancelled above; row's
                // build_claimed_at is now stale. The sweeper will reclaim it
                // on its next tick (stale_threshold after the last
                // heartbeat). Do NOT call mark_build_failed — the row should
                // be reset to `pending`, not terminally failed.
                OnTimeout::LeaveForSweeper => {
                    warn!(
                        %package_id,
                        elapsed_s = elapsed.as_secs(),
                        "build timed out; leaving row for stale-build sweeper to reset"
                    );
                    Ok(())
                }
                OnTimeout::MarkFailed => {
                    let reason = timed_out_reason(elapsed);
                    warn!(%package_id, %reason, "build timed out; the row is written failed");
                    registry.mark_build_failed(package_id, &reason).await
                }
            }
        }
    }
}

/// The maximum number of packages that one pass of [`describe_pass`]
/// describes. The pass runs between builds, on the sweep tick. A small batch
/// stops a new upload from waiting behind a long list.
const DESCRIBE_PASS_BATCH: i64 = 5;

/// Describe the packages in service that have no metadata document in the
/// format of this compiler (CLOACINA-T-1074). These are packages built
/// before the document existed. They are also packages that took their build
/// from an identical upload. It returns the number of packages it worked on.
///
/// No build runs and no row leaves service. A child process describes the
/// stored library, or the stored archive of a Python package. When the child
/// can describe a package, the package gets its document. Else the package
/// gets `describe_error` with the reason. This compiler version does not try
/// that package again.
pub async fn describe_pass(
    registry: &WorkflowRegistryImpl<PackageBlobStore>,
    config: &CompilerConfig,
) -> usize {
    match try_describe_pass(registry, config).await {
        Ok(count) => count,
        Err(PassError { worked, error }) => {
            warn!(%error, "the describe pass failed");
            worked
        }
    }
}

/// The error of a pass that could not list its rows, or could not write the
/// result of one.
#[derive(Debug)]
pub(crate) struct PassError {
    /// The rows the pass worked on before it stopped (0 when the list failed).
    pub worked: usize,
    pub error: cloacina::registry::RegistryError,
}

/// [`describe_pass`], which returns the first database error.
/// `--maintenance` ends with exit 1 on it (CLOACINA-T-1408).
// Cognitive complexity 30 (limit 25), 9 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn try_describe_pass(
    registry: &WorkflowRegistryImpl<PackageBlobStore>,
    config: &CompilerConfig,
) -> Result<usize, PassError> {
    let packages = registry
        .list_undescribed_packages(DESCRIBE_PASS_BATCH)
        .await
        .map_err(|error| PassError { worked: 0, error })?;
    let count = packages.len();
    let mut first_error = None;
    for package in packages {
        let described = crate::build::describe_existing(registry, package.id, config)
            .await
            .map_err(|reason| crate::build::name_memory_limit(reason, config));
        let stored = match &described {
            Ok(document) => {
                info!(
                    package_id = %package.id,
                    package_name = %package.package_name,
                    version = %package.version,
                    tasks = document.tasks.len(),
                    "described a package built before"
                );
                metrics::counter!("cloacina_compiler_describes_total", "status" => "ok")
                    .increment(1);
                registry
                    .store_package_description(package.id, document)
                    .await
            }
            Err(reason) => {
                warn!(
                    package_id = %package.id,
                    package_name = %package.package_name,
                    version = %package.version,
                    %reason,
                    "a package built before cannot be described"
                );
                metrics::counter!("cloacina_compiler_describes_total", "status" => "failed")
                    .increment(1);
                registry.store_describe_error(package.id, reason).await
            }
        };
        if let Err(e) = stored {
            warn!(%e, package_id = %package.id, "storing the describe result failed");
            first_error.get_or_insert(e);
        }
    }
    match first_error {
        None => Ok(count),
        Some(error) => Err(PassError {
            worked: count,
            error,
        }),
    }
}

/// The maximum number of packages that one pass of [`interface_pass`]
/// checks. A check can rebuild a package, so the batch is small.
const INTERFACE_PASS_BATCH: i64 = 5;

/// The maximum length of the text of a failed rebuild in the reason that a
/// team reads.
const MAX_WHY: usize = 2000;

/// The failed maintenance fetches of a package after which the interface
/// pass marks it as needing a new publish (CLOACINA-T-1499). With the waits
/// of `fetch_retry_delay`, the fifth try is about 7 hours after the first.
/// A source that is down for a few hours gets each try. A team whose source
/// stays down learns of it the same day.
pub const MAX_FETCH_TRIES: u32 = 5;

/// The wait before the first try again after a failed maintenance fetch.
const FIRST_FETCH_RETRY: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The wait before the next try when the maintenance fetch could not use the
/// tenant's package sources (CLOACINA-T-1499). It counts no failed fetch, so
/// it does not grow: a fault in the sources starts at most four maintenance
/// builds an hour.
const SOURCES_RETRY: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// The wait after the `failures`-th failed maintenance fetch of a package:
/// 5, 20, 80 and 320 minutes.
fn fetch_retry_delay(failures: u32) -> std::time::Duration {
    FIRST_FETCH_RETRY.saturating_mul(4u32.saturating_pow(failures.saturating_sub(1)))
}

/// Check the packages in service for the plugin interface of this compiler
/// (CLOACINA-T-1085). It checks rows that have no recorded interface, or
/// another one, and that no check for this interface has seen yet. It
/// returns the number of rows it worked on.
///
/// A Python package has no interface, so the pass records it as checked. An
/// exception is a Python package with a bundled native provider: the library
/// of the provider has the fidius ABI of its build (CLOACINA-T-1734). The
/// describe child opens it. When it does not load here, the pass marks the
/// row as needing a new publish: only a new release of the provider helps.
///
/// For a Rust package, the describe child opens the stored library. When it
/// opens, the row gets this interface.
///
/// A library built for another interface or fidius ABI gets one rebuild from
/// its kept source, in place. The package stays in service during the
/// rebuild. When the rebuild has this interface, the row gets the new
/// library and runs with no publish.
///
/// The rebuild can fail, or not have this interface, because the package or
/// its Cargo.lock pins the old minor. Then the pass marks the row as needing
/// a new publish, with the reason and the step. The pass checks each row
/// once for each interface version, across restarts and replicas.
pub async fn interface_pass(
    registry: &WorkflowRegistryImpl<PackageBlobStore>,
    config: &CompilerConfig,
) -> usize {
    match try_interface_pass(registry, config).await {
        Ok(count) => count,
        Err(PassError { worked, error }) => {
            warn!(%error, "the interface pass failed");
            worked
        }
    }
}

/// [`interface_pass`], which returns the first database error.
/// `--maintenance` ends with exit 1 on it (CLOACINA-T-1408).
pub(crate) async fn try_interface_pass(
    registry: &WorkflowRegistryImpl<PackageBlobStore>,
    config: &CompilerConfig,
) -> Result<usize, PassError> {
    let packages = registry
        .list_packages_to_check_interface(INTERFACE_PASS_BATCH)
        .await
        .map_err(|error| PassError { worked: 0, error })?;
    let count = packages.len();
    let mut first_error = None;
    for package in packages {
        if let Err(e) = check_interface(registry, &package, config).await {
            warn!(%e, package_id = %package.id, "storing the interface check failed");
            first_error.get_or_insert(e);
        }
    }
    match first_error {
        None => Ok(count),
        Some(error) => Err(PassError {
            worked: count,
            error,
        }),
    }
}

// Cognitive complexity 46 (limit 25), 18 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn check_interface(
    registry: &WorkflowRegistryImpl<PackageBlobStore>,
    package: &cloacina::registry::workflow_registry::InterfaceCheck,
    config: &CompilerConfig,
) -> Result<(), cloacina::registry::RegistryError> {
    use cloacina::registry::RegistryError;
    use cloacina::registry::plugin_interface::{
        built_for_of_error, is_stale_artifact_error, needs_new_build_reason,
        refused_rebuild_reason, stale_rebuild_reason,
    };

    let mark = |built_for: Option<u32>, reason: String| async move {
        warn!(
            package_id = %package.id,
            package_name = %package.package_name,
            version = %package.version,
            %reason,
            "a package needs a new publish"
        );
        metrics::counter!("cloacina_compiler_interface_checks_total", "status" => "needs_new_build")
            .increment(1);
        registry
            .mark_needs_new_build(package.id, built_for, &reason)
            .await
            .map(|_| ())
    };

    let library = registry
        .get_compiled_data_by_id(package.id)
        .await?
        .unwrap_or_default();
    // A Python package: no plugin interface of its own.
    if library.is_empty() && !registry.has_native_provider(package.id).await? {
        registry.record_interface_checked(package.id).await?;
        return Ok(());
    }
    // CLOACINA-T-1781: the describe child opens the library. That runs code of
    // the author.
    match registry.check_package_author(package.id).await {
        Ok(()) => {}
        Err(
            e @ (RegistryError::AuthorRefused { .. } | RegistryError::VersionBeforeCatalog { .. }),
        ) => {
            let old = package.plugin_interface_version;
            return mark(old, refused_rebuild_reason(old, &e.to_string())).await;
        }
        Err(e) => return Err(e),
    }
    if library.is_empty() {
        match crate::build::describe_existing(registry, package.id, config).await {
            Ok(_) => {
                registry.record_interface_current(package.id).await?;
            }
            Err(reason) if is_stale_artifact_error(&reason) => {
                let built_for = built_for_of_error(&reason);
                mark(built_for, stale_rebuild_reason(built_for, &reason)).await?;
            }
            Err(reason) => {
                warn!(
                    package_id = %package.id,
                    package_name = %package.package_name,
                    version = %package.version,
                    %reason,
                    "a package with a native provider cannot be described; not an interface \
                     mismatch"
                );
                registry.record_interface_checked(package.id).await?;
            }
        }
        return Ok(());
    }
    let opened = crate::build::open_stored_library(&library, config).await;
    let stale = match opened {
        Ok(()) => {
            registry.record_interface_current(package.id).await?;
            return Ok(());
        }
        Err(reason) if is_stale_artifact_error(&reason) => reason,
        Err(reason) => {
            // Not the interface: the describe pass reports what it can.
            warn!(
                package_id = %package.id,
                package_name = %package.package_name,
                version = %package.version,
                %reason,
                "the stored library of a package does not open; not an interface mismatch"
            );
            registry.record_interface_checked(package.id).await?;
            return Ok(());
        }
    };
    let old = built_for_of_error(&stale).or(package.plugin_interface_version);
    info!(
        package_id = %package.id,
        package_name = %package.package_name,
        version = %package.version,
        built_for = ?old,
        "a package was built for another plugin interface; one rebuild from its kept source"
    );
    // CLOACINA-T-1496, CLOACINA-T-1499: the fetch container of the
    // maintenance build could not fetch for this package. An offline rebuild
    // cannot work, so the package waits for a later maintenance build.
    if let Some(handoff) = config.fetched.as_ref() {
        if let Some(reason) = &handoff.sources_failed {
            warn!(
                package_id = %package.id,
                package_name = %package.package_name,
                version = %package.version,
                %reason,
                wait_s = SOURCES_RETRY.as_secs(),
                "the maintenance fetch could not use the package sources; the rebuild waits"
            );
            registry
                .defer_interface_check(package.id, SOURCES_RETRY)
                .await?;
            return Ok(());
        }
        if let Some(reason) = handoff.fetch_failed.get(&package.id) {
            return fetch_failed(registry, package, old, reason).await;
        }
    }
    match crate::build::execute_build(registry, package.id, config).await {
        crate::build::BuildOutcome::Success {
            artifact,
            task_docs,
            declared_params,
            declared_surfaces,
            document: Some(document),
        } if !artifact.is_empty() => {
            let written = registry
                .replace_build_in_place(
                    package.id,
                    artifact,
                    &document,
                    task_docs,
                    declared_params,
                    declared_surfaces,
                )
                .await;
            let written = match written {
                Err(e @ RegistryError::AuthorRefused { .. }) => {
                    return mark(old, refused_rebuild_reason(old, &e.to_string())).await;
                }
                written => written?,
            };
            if written {
                info!(
                    package_id = %package.id,
                    package_name = %package.package_name,
                    version = %package.version,
                    "the rebuild from kept source has this plugin interface; the package runs \
                     with no new publish"
                );
                metrics::counter!("cloacina_compiler_interface_checks_total", "status" => "rebuilt")
                    .increment(1);
            }
            Ok(())
        }
        crate::build::BuildOutcome::Success { .. } => {
            let why = "the rebuild gave no library or no metadata document";
            mark(old, needs_new_build_reason(old, why)).await
        }
        crate::build::BuildOutcome::Failed(err) => {
            let built_for = built_for_of_error(&err).or(old);
            let reason = if is_stale_artifact_error(&err) {
                stale_rebuild_reason(built_for, &err)
            } else {
                needs_new_build_reason(built_for, &format!("the rebuild failed: {}", tail(&err)))
            };
            mark(built_for, reason).await
        }
        crate::build::BuildOutcome::TimedOut { elapsed } => {
            let why = format!("the rebuild timed out after {}s", elapsed.as_secs());
            mark(old, needs_new_build_reason(old, &why)).await
        }
    }
}

/// A failed maintenance fetch for a package that needs a rebuild
/// (CLOACINA-T-1499). Before the last try, it counts the failure and sets
/// the next try. The package is not due until then, so the server starts no
/// maintenance build for it. After [`MAX_FETCH_TRIES`] failures, it marks the
/// package as needing a new publish, with the reason and the step to fix the
/// source.
async fn fetch_failed(
    registry: &WorkflowRegistryImpl<PackageBlobStore>,
    package: &cloacina::registry::workflow_registry::InterfaceCheck,
    built_for: Option<u32>,
    reason: &str,
) -> Result<(), cloacina::registry::RegistryError> {
    let failures = package.fetch_failures.saturating_add(1);
    if failures < MAX_FETCH_TRIES {
        let wait = fetch_retry_delay(failures);
        warn!(
            package_id = %package.id,
            package_name = %package.package_name,
            version = %package.version,
            %reason,
            failures,
            wait_s = wait.as_secs(),
            "the maintenance fetch for a package failed; the rebuild waits for the next try"
        );
        registry
            .record_fetch_failure(package.id, failures, wait)
            .await?;
        return Ok(());
    }
    let reason = cloacina::registry::plugin_interface::fetch_failed_reason(
        built_for,
        failures,
        &tail(reason),
    );
    warn!(
        package_id = %package.id,
        package_name = %package.package_name,
        version = %package.version,
        %reason,
        "a package needs a new publish"
    );
    metrics::counter!("cloacina_compiler_interface_checks_total", "status" => "needs_new_build")
        .increment(1);
    registry
        .mark_needs_new_build(package.id, built_for, &reason)
        .await
        .map(|_| ())
}

/// The end of a long text, cut on a character boundary.
fn tail(text: &str) -> String {
    let text = text.trim();
    if text.len() <= MAX_WHY {
        return text.to_string();
    }
    let mut start = text.len() - MAX_WHY;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

/// What a loop needs to wait for a tenant schema that no longer exists
/// (CLOACINA-T-1686).
pub(crate) struct SchemaWatch {
    /// The pool of the compiler.
    pub(crate) database: cloacina::database::Database,
    /// What `/v1/status` reads.
    pub(crate) status: crate::health::StatusSource,
}

impl SchemaWatch {
    /// A database call of the loop failed. After an operator removes the
    /// tenant of this compiler, each later call fails too. The pool gives no
    /// connection for a schema that does not exist. So the loop waits here
    /// for the schema, with `/v1/status` at `waiting_for_schema`, and makes
    /// no database call of its own meanwhile. A compiler of `public` and a
    /// failure with a different cause return at once.
    async fn wait_while_gone(
        &self,
        registry: &Arc<WorkflowRegistryImpl<PackageBlobStore>>,
        shutdown: &CancellationToken,
    ) {
        let Some(schema) = self.database.schema() else {
            return;
        };
        let settings = crate::schema_wait::WaitSettings::default();
        let wait = crate::schema_wait::wait_while_gone(
            schema,
            &settings,
            || self.status.schema_missing(),
            || async {
                self.database
                    .tenant_schema_exists()
                    .await
                    .map(|present| present.unwrap_or(true))
            },
        );
        tokio::select! {
            _ = shutdown.cancelled() => {}
            waited = wait => {
                if waited {
                    self.status.ready(Arc::clone(registry));
                }
            }
        }
    }
}

// Cognitive complexity 64 (limit 25), 15 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn run(
    registry: Arc<WorkflowRegistryImpl<PackageBlobStore>>,
    schema_watch: SchemaWatch,
    config: CompilerConfig,
    shutdown: CancellationToken,
) -> Result<()> {
    let mut poll_ticker = tokio::time::interval(config.poll_interval);
    poll_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut sweep_ticker = tokio::time::interval(config.sweep_interval);
    sweep_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                info!("shutdown requested — exiting build loop");
                return Ok(());
            }
            _ = poll_ticker.tick() => {
                match registry.claim_next_build().await {
                    Ok(Some(claim)) => {
                        info!(
                            package_id = %claim.id,
                            package_name = %claim.package_name,
                            version = %claim.version,
                            "claimed build"
                        );
                        if let Err(e) = run_build_with_heartbeat(
                            Arc::clone(&registry),
                            claim.id,
                            &config,
                            OnTimeout::LeaveForSweeper,
                        )
                        .await
                        {
                            warn!(%e, package_id = %claim.id, "writing the build result failed");
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        warn!(%e, "claim_next_build failed; backing off one tick");
                        schema_watch.wait_while_gone(&registry, &shutdown).await;
                    }
                }
            }
            _ = sweep_ticker.tick() => {
                match registry.sweep_stale_builds(config.stale_threshold).await {
                    Ok(0) => {}
                    Ok(n) => {
                        info!(reset = n, "swept stale builds");
                        metrics::counter!("cloacina_compiler_sweep_resets_total")
                            .increment(n as u64);
                    }
                    Err(e) => warn!(%e, "sweep_stale_builds failed"),
                }
                // CLOACINA-T-1074: packages in service with no metadata
                // document get one, from their stored build.
                describe_pass(&registry, &config).await;
                // CLOACINA-T-1085: packages in service built for another
                // plugin interface get one rebuild, or the mark.
                interface_pass(&registry, &config).await;
                // SQL-derived queue-depth gauge (REC-06 / COLLIERY-I-0107 pattern) —
                // re-seeded every sweep tick so a panic between
                // enqueue/dequeue can't drift the gauge. Best-effort:
                // stats failure logs and the prior tick's value is
                // retained rather than zeroing.
                match registry.build_queue_stats().await {
                    Ok(stats) => {
                        metrics::gauge!(
                            "cloacina_compiler_queue_depth",
                            "state" => "queued",
                        )
                        .set(stats.pending as f64);
                        metrics::gauge!(
                            "cloacina_compiler_queue_depth",
                            "state" => "building",
                        )
                        .set(stats.building as f64);
                    }
                    Err(e) => {
                        warn!(%e, "build_queue_stats failed; queue_depth gauge not refreshed");
                    }
                }
            }
        }
    }
}

/// Store a per-target build. The signature says that the library has the plugin
/// interface of this compiler, so the describe child opens it first
/// (CLOACINA-T-1781).
async fn store_target_build(
    registry: &WorkflowRegistryImpl<PackageBlobStore>,
    package_id: uuid::Uuid,
    target: &str,
    library: Vec<u8>,
    config: &CompilerConfig,
) -> Result<bool, String> {
    crate::build::open_stored_library(&library, config).await?;
    registry
        .store_target_build(package_id, target, library)
        .await
        .map_err(|e| e.to_string())
}

/// CLOACINA-T-0780: the loop of a per-target compiler. It does not claim
/// pending rows. It scans and fills `package_artifacts` for
/// `config.build_target`. It finds the successful packages of this schema
/// that have no artifact for this architecture.
///
/// It builds each one from the kept source, signs it and stores it. The build
/// is NATIVE, so run the container on that architecture (for example docker
/// `platform: linux/amd64`). The loop only adds rows, and a second run gives the
/// same result. It never changes the
/// primary build in `workflow_packages`. So a primary compiler and this loop
/// can run side by side with no race.
// Cognitive complexity 94 (limit 25), 17 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn run_per_target(
    registry: Arc<WorkflowRegistryImpl<PackageBlobStore>>,
    schema_watch: SchemaWatch,
    config: CompilerConfig,
    shutdown: CancellationToken,
) -> Result<()> {
    let target = config
        .build_target
        .clone()
        .expect("run_per_target requires build_target");
    let name_filter = config.build_target_package.clone();
    // tenant_id is NULL in every schema (the schema IS the isolation); the DB
    // handle is already schema-scoped, so scope DAL queries by IS NULL (None).
    let dal = cloacina::dal::DAL::new(schema_watch.database.clone());

    let mut poll_ticker = tokio::time::interval(config.poll_interval);
    poll_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    info!(%target, ?name_filter, "per-target compiler: scan-and-fill package_artifacts");

    // CLOACINA-T-0780: packages that FAILED to build for this target — skip them on
    // later scans so a package that can't build for this arch (e.g. too heavy to
    // compile under emulation, rustc-LLVM OOM) doesn't get retried every tick
    // forever, burning CPU/disk. It simply has no artifact for this arch and runs
    // where it does. Cleared only on process restart (a transient cause may resolve).
    let mut failed: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                info!("shutdown requested — exiting per-target loop");
                return Ok(());
            }
            _ = poll_ticker.tick() => {
                let mut missing = match dal
                    .workflow_packages()
                    .find_packages_missing_target_artifact(&target, None, name_filter.as_deref())
                    .await
                {
                    Ok(m) => m,
                    Err(e) => {
                        warn!(%e, "find_packages_missing_target_artifact failed; backing off one tick");
                        schema_watch.wait_while_gone(&registry, &shutdown).await;
                        continue;
                    }
                };
                // CLOACINA-T-0908: also fill missing per-arch NATIVE provider
                // bundles. `execute_build` re-bundles providers as part of the
                // rebuild (storing triple-keyed rows via config.build_target),
                // so a package that HAS its artifact but LACKS this arch's
                // native provider rows still needs one pass through the loop.
                match dal
                    .workflow_packages()
                    .find_packages_missing_target_provider(&target, None, name_filter.as_deref())
                    .await
                {
                    Ok(provider_missing) => {
                        for entry in provider_missing {
                            if !missing.iter().any(|(id, _, _)| *id == entry.0) {
                                info!(name = %entry.1, version = %entry.2, %target,
                                      "per-target: native provider bundle missing for this arch");
                                missing.push(entry);
                            }
                        }
                    }
                    Err(e) => {
                        warn!(%e, "find_packages_missing_target_provider failed; skipping provider fill this tick");
                    }
                }
                for (package_id, name, version) in missing {
                    if failed.contains(&(name.clone(), version.clone())) {
                        continue; // already failed this run — don't retry-loop on it
                    }
                    info!(%name, %version, %target, "per-target: building artifact");
                    match crate::build::execute_build(&registry, package_id.0, &config).await {
                        crate::build::BuildOutcome::Success { artifact, .. } => {
                            // CLOACINA-T-0780: an empty artifact means there is no
                            // arch-specific cdylib — an interpreted (e.g. Python)
                            // package that runs from its source on ANY agent. There's
                            // nothing to build per-arch, so skip it; storing an empty
                            // row would hand an agent an empty `.so` to load.
                            if artifact.is_empty() {
                                info!(
                                    %name, %version, %target,
                                    "per-target: no cdylib (arch-independent package) — skipping"
                                );
                            } else {
                                match store_target_build(
                                    &registry, package_id.0, &target, artifact, &config,
                                )
                                .await
                                {
                                    Ok(true) => info!(
                                        %name, %version, %target,
                                        "per-target: stored artifact"
                                    ),
                                    Ok(false) => info!(
                                        %name, %version, %target,
                                        "per-target: the version is no longer in service"
                                    ),
                                    Err(err) => {
                                        warn!(%name, %err, "per-target: the build is not stored");
                                        failed.insert((name, version));
                                    }
                                }
                            }
                        }
                        crate::build::BuildOutcome::Failed(err) => {
                            warn!(%name, %err, "per-target: build failed — won't retry this run");
                            failed.insert((name, version));
                        }
                        crate::build::BuildOutcome::TimedOut { elapsed } => {
                            warn!(
                                %name,
                                elapsed_s = elapsed.as_secs(),
                                "per-target: build timed out — won't retry this run"
                            );
                            failed.insert((name, version));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1499: each wait of a failed maintenance fetch is four times
    /// the wait before it. The last try is about 7 hours after the first.
    #[test]
    fn the_fetch_tries_back_off() {
        let minutes: Vec<u64> = (1..MAX_FETCH_TRIES)
            .map(|n| fetch_retry_delay(n).as_secs() / 60)
            .collect();
        assert_eq!(minutes, [5, 20, 80, 320]);
        assert_eq!(minutes.iter().sum::<u64>(), 425);
        assert!(fetch_retry_delay(u32::MAX) >= fetch_retry_delay(MAX_FETCH_TRIES));
    }
}
