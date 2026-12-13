/*
 *  Copyright 2025-2026 Colliery Software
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

//! The load and the unload of packages, and the registration of their tasks and workflows.

use tracing::{debug, error, info, warn};

use super::{PackageState, RegistryReconciler};
use crate::Runtime;
use crate::registry::error::{LoaderError, RegistryError};
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};
use crate::task::TaskNamespace;
use std::sync::Arc;

/// Parses the `poll_interval` string of trigger metadata as a humantime
/// duration (for example "5s", "500ms", "1m"). Returns `None` for a value
/// that does not parse. The callers then use a safe constant.
/// `step_load_custom_triggers` uses it for the FFI trigger adapters of packaged
/// cdylibs. The cdylib serializes the duration as a string in `TriggerPackageMetadata`.
pub(super) fn parse_humantime_duration(s: &str) -> Option<std::time::Duration> {
    let trimmed = s.trim();
    if let Some(num) = trimmed.strip_suffix("ms") {
        num.trim()
            .parse::<u64>()
            .ok()
            .map(std::time::Duration::from_millis)
    } else if let Some(num) = trimmed.strip_suffix('s') {
        num.trim()
            .parse::<u64>()
            .ok()
            .map(std::time::Duration::from_secs)
    } else if let Some(num) = trimmed.strip_suffix('m') {
        num.trim()
            .parse::<u64>()
            .ok()
            .map(|m| std::time::Duration::from_secs(m * 60))
    } else if let Some(num) = trimmed.strip_suffix('h') {
        num.trim()
            .parse::<u64>()
            .ok()
            .map(|h| std::time::Duration::from_secs(h * 3600))
    } else {
        trimmed
            .parse::<u64>()
            .ok()
            .map(std::time::Duration::from_secs)
    }
}

/// Writes the cdylib bytes to a temp path and opens the library with fidius
/// (dlopen). The returned `PluginHandle` keeps the library open. Drop it to
/// release the library. `step_load_custom_triggers` uses it to register FFI
/// `Trigger` adapters for packaged cdylibs. The inventory submissions of such a
/// cdylib do not reach the `inventory::iter` of the host, because of the
/// linker boundary.
fn load_plugin_handle_from_bytes(library_data: &[u8]) -> Result<fidius_host::PluginHandle, String> {
    use std::io::Write;
    let library_extension = crate::registry::loader::package_loader::get_library_extension();
    let temp_dir = tempfile::TempDir::new().map_err(|e| format!("temp dir: {}", e))?;
    let temp_path = temp_dir
        .path()
        .join(format!("trigger_plugin.{}", library_extension));
    {
        let mut f =
            std::fs::File::create(&temp_path).map_err(|e| format!("create temp library: {}", e))?;
        f.write_all(library_data)
            .map_err(|e| format!("write temp library: {}", e))?;
    }
    let loaded = crate::registry::loader::load_native_library(&temp_path)
        .map_err(|e| format!("dlopen failed: {}", e))?;
    // CLOACINA-T-1099: the trigger's log lines go to this process's log.
    crate::registry::loader::package_loader::bind_engine_log(&loaded, &temp_path);
    let plugin = loaded
        .plugins
        .into_iter()
        .next()
        .ok_or_else(|| "library exposes no fidius plugins".to_string())?;
    // CLOACINA-T-1209: no trigger call into a library of another interface.
    crate::registry::plugin_interface::check_plugin_interface(plugin.info.interface_version)?;
    let handle = fidius_host::PluginHandle::from_loaded(plugin);
    // Leak the temp_dir so the file path stays valid for the lifetime
    // of the dlopen handle. The OS reclaims on process exit; for the
    // long-running daemon/server use case this matches the intended
    // load lifecycle (one tempdir per package, dropped on full process
    // restart).
    std::mem::forget(temp_dir);
    Ok(handle)
}

/// Returns the reason that a computation graph did not load into the scheduler
/// (CLOACINA-T-1153). Each such error fails the package load. For a graph whose
/// reactor runs with a different contract (CLOACINA-T-1135), the reason also gives the fix.
fn graph_load_reason(graph: &str, error: &str) -> String {
    if error.contains("different contract") {
        format!(
            "computation graph '{graph}' cannot bind to its reactor: {error}. A reactor of \
             another package keeps its own input strategy; give the graph the same \
             `input_strategy` in package.toml"
        )
    } else {
        format!("computation graph '{graph}' cannot be loaded: {error}")
    }
}

/// Returns the reason for the refusal of a subscriber whose accumulators are
/// not all in the contract of its upstream reactor (CLOACINA-T-1262).
fn outside_contract_reason(
    graph: &str,
    upstream_reactor: &str,
    missing: &[String],
    upstream_accumulators: &[String],
) -> String {
    format!(
        "computation graph '{graph}' subscribes to reactor '{upstream_reactor}' but declares \
         accumulator(s) {missing:?} that are not part of the upstream reactor's contract \
         (upstream declares {upstream_accumulators:?})"
    )
}

/// Returns the names of the reactors of a package view.
fn reactor_names_of(view: &PackageLoadView) -> Vec<String> {
    view.reactors.iter().map(|r| r.name.clone()).collect()
}

impl RegistryReconciler {
    /// Loads a package into the global registries.
    ///
    /// The compiler (COLLIERY-I-0096) runs all `cargo build` calls, so the
    /// reconciler compiles nothing. It does these steps:
    /// 1. It gets the source archive and the compiled cdylib (`compiled_data`)
    ///    from the workflow registry. `get_workflow` returns only packages
    ///    with `build_status = 'success'`.
    /// 2. It unpacks the source to read the manifest and, for Python, the tasks.
    /// 3. It loads by language: for Rust it gives `compiled_data` to fidius
    ///    FFI, and for Python it imports the source.
    ///
    /// In [`PackageLoadMode::MetadataOnly`](super::PackageLoadMode::MetadataOnly),
    /// it registers the package from its metadata document in place of step 3.
    /// When the load fails, it deletes the schedule rows that the load made.
    pub(super) async fn load_package(
        &self,
        metadata: WorkflowMetadata,
    ) -> Result<(), RegistryError> {
        // CLOACINA-T-0918: early load steps persist schedule rows (cron +
        // poll) through the CronWorkflowRegistrar. If a LATER step fails,
        // the package never becomes tracked, `unload_package` never runs
        // for it, and those rows are orphaned ghosts that keep firing /
        // showing in the Triggers view. Collect every schedule id the load
        // gets and roll back the ones it made on any failure.
        //
        // CLOACINA-T-1057: the register calls are upserts, so a re-load
        // gets the id of a row that already exists. That row holds
        // `last_run_at` / `next_run_at`; the rollback must leave it. The
        // ids that exist before the load tell the two apart.
        let existing_schedule_ids = self.schedule_ids_before_load(&metadata).await?;
        let mut created_schedule_ids: Vec<String> = Vec::new();
        let result = self
            .load_package_inner(metadata.clone(), &mut created_schedule_ids)
            .await;
        if result.is_err() && !created_schedule_ids.is_empty() {
            self.rollback_schedule_rows(&metadata, &created_schedule_ids, &existing_schedule_ids)
                .await;
        }
        if result.is_err() {
            self.loaded_signatures.write().await.remove(&metadata.id);
        }
        result
    }

    /// Returns the ids of the schedule rows that exist before a load starts
    /// (CLOACINA-T-1057). With no registrar, the set is empty, because the load
    /// then writes no row. When the read of the rows fails, the load does not
    /// start. So it writes nothing that it cannot roll back safely.
    pub(super) async fn schedule_ids_before_load(
        &self,
        metadata: &WorkflowMetadata,
    ) -> Result<std::collections::HashSet<String>, RegistryError> {
        let Some(registrar) = self.cron_registrar.as_ref() else {
            return Ok(std::collections::HashSet::new());
        };
        registrar
            .existing_schedule_ids()
            .await
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!(
                    "Package {} v{}: failed to read the existing schedule rows before the load: {}",
                    metadata.package_name, metadata.version, e
                ),
            })
    }

    /// Deletes, as well as it can, the schedule rows that a failed load made
    /// (CLOACINA-T-0918). It does the same as the schedule cleanup of the unload.
    /// It logs a failure and does not return it, because the load error is the
    /// main signal. It keeps a row in `existing_before_load`, because this load
    /// did not make it (CLOACINA-T-1057).
    pub(super) async fn rollback_schedule_rows(
        &self,
        metadata: &WorkflowMetadata,
        schedule_ids: &[String],
        existing_before_load: &std::collections::HashSet<String>,
    ) {
        let Some(registrar) = self.cron_registrar.as_ref() else {
            // Ids can only exist if a registrar was attached during the
            // load, so this is unreachable in practice — but degrade loudly.
            warn!(
                "Package {} v{}: {} schedule row(s) created by a failed load but no \
                 registrar attached for rollback — rows may stay live in the DB",
                metadata.package_name,
                metadata.version,
                schedule_ids.len()
            );
            return;
        };
        let mut dropped = 0usize;
        let mut kept = 0usize;
        for schedule_id in schedule_ids {
            if existing_before_load.contains(schedule_id) {
                kept += 1;
                continue;
            }
            match registrar.unregister_cron_workflow(schedule_id).await {
                Ok(()) => dropped += 1,
                Err(e) => warn!(
                    "Package {} v{}: failed to roll back schedule '{}' after failed load: {}",
                    metadata.package_name, metadata.version, schedule_id, e
                ),
            }
        }
        info!(
            "Package {} v{}: rolled back {}/{} schedule row(s) after failed load, \
             kept {} that existed before it",
            metadata.package_name,
            metadata.version,
            dropped,
            schedule_ids.len() - kept,
            kept
        );
    }

    async fn load_package_inner(
        &self,
        metadata: WorkflowMetadata,
        created_schedule_ids: &mut Vec<String>,
    ) -> Result<(), RegistryError> {
        debug!(
            "Loading package: {} v{}",
            metadata.package_name, metadata.version
        );

        // Get the package archive data from the registry
        let loaded_workflow = self
            .registry
            .get_workflow(&metadata.package_name, &metadata.version)
            .await?
            .ok_or_else(|| RegistryError::PackageNotFound {
                package_name: metadata.package_name.clone(),
                version: metadata.version.clone(),
            })?;

        // CLOACINA-T-0571, CLOACINA-T-1062: the signature check at load.
        // With `require_signatures` on, a package loads only when a
        // signature stored for the tenant's org or the server org verifies
        // against a live trusted key of one of them (CLOACINA-A-0018: the
        // tenant's org first). The upload route makes the same check; this
        // one also refuses a package that did not come through it, and one
        // whose signer was revoked since the upload.
        if self.config.require_signatures {
            let org_ids = self.config.signature_org_ids();
            let package_label = format!("{} v{}", metadata.package_name, metadata.version);
            let checked = self
                .registry
                .verify_package_signature(
                    &loaded_workflow.package_data,
                    &org_ids,
                    self.config.signature_trust_database.as_ref(),
                )
                .await
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!("signature check failed for {package_label}: {e}"),
                })?;
            match checked {
                Ok(verified) => {
                    crate::security::audit::log_package_load_success(
                        verified.trusted_by,
                        &package_label,
                        &verified.package_hash,
                        Some(&verified.signer_fingerprint),
                        /* signature_verified */ true,
                    );
                    // CLOACINA-T-1119: kept for the check after a revoke.
                    // `load_package` drops it when the load fails later.
                    self.loaded_signatures
                        .write()
                        .await
                        .insert(metadata.id, verified);
                }
                Err(refusal) => {
                    let msg = format!(
                        "package {package_label} has no signature that passes the load check \
                         ({}): {}; refusing to load (require_signatures=true)",
                        refusal.code, refusal.reason
                    );
                    tracing::warn!(
                        package_name = %metadata.package_name,
                        package_version = %metadata.version,
                        tenant_id = %self.config.default_tenant_id,
                        code = refusal.code,
                        "{}",
                        msg
                    );
                    crate::security::audit::log_package_load_failure(
                        org_ids[0],
                        &package_label,
                        &msg,
                        refusal.code,
                    );
                    return Err(RegistryError::RegistrationFailed { message: msg });
                }
            }
        }

        // --- Step 1: write archive to a temp file ---
        let work_dir = tempfile::TempDir::new().map_err(|e| RegistryError::RegistrationFailed {
            message: format!("Failed to create temp dir: {}", e),
        })?;

        let archive_path = work_dir.path().join(format!(
            "{}-{}.cloacina",
            metadata.package_name, metadata.version
        ));

        tokio::fs::write(&archive_path, &loaded_workflow.package_data)
            .await
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!("Failed to write archive to temp file: {}", e),
            })?;

        // --- Step 2: unpack archive ---
        let extract_dir = work_dir.path().join("source");
        tokio::fs::create_dir_all(&extract_dir).await.map_err(|e| {
            RegistryError::RegistrationFailed {
                message: format!("Failed to create extract dir: {}", e),
            }
        })?;

        let archive_path_clone = archive_path.clone();
        let extract_dir_clone = extract_dir.clone();
        let source_dir = tokio::task::spawn_blocking(move || {
            cloacina_workflow_plugin::unpack_limit::unpack_package(
                &archive_path_clone,
                &extract_dir_clone,
            )
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!("Failed to unpack source archive: {}", e),
            })
        })
        .await
        .map_err(|e| RegistryError::RegistrationFailed {
            message: format!("spawn_blocking failed during unpack: {}", e),
        })??;

        // --- Step 3: load manifest and validate ---
        // T-E / COLLIERY-I-0101: `#[serde(deny_unknown_fields)]` on CloacinaMetadata
        // makes legacy `package_type` and `[[triggers]]` keys hard-error at
        // deserialization. Wrap the deserializer error with a friendlier
        // migration hint so users see what to change rather than the raw
        // "unknown field" message.
        let source_dir_clone = source_dir.clone();
        let pkg_name_for_err = metadata.package_name.clone();
        let cloacina_manifest = tokio::task::spawn_blocking(move || {
            cloacina_workflow_plugin::manifest::load_resolved_manifest(&source_dir_clone).map_err(
                |e| {
                    let raw = e.to_string();
                    let migration_hint = if raw.contains("package_type") {
                        " — `package_type` was removed in CLOACI-I-0102; primitives are now \
                     self-declared via the unified `cloacina::package!()` shell macro and \
                     per-primitive macros (`#[workflow]`, `#[reactor]`, `#[trigger]`, \
                     `#[computation_graph]`)"
                    } else if raw.contains("triggers") {
                        " — `[[triggers]]` in package.toml was removed in CLOACI-I-0102; declare \
                     workflow → trigger subscriptions via `#[workflow(triggers = [...])]` on \
                     the workflow module instead"
                    } else {
                        ""
                    };
                    RegistryError::RegistrationFailed {
                        message: format!(
                            "Failed to load package.toml for {}: {}{}",
                            pkg_name_for_err, raw, migration_hint
                        ),
                    }
                },
            )
        })
        .await
        .map_err(|e| RegistryError::RegistrationFailed {
            message: format!("spawn_blocking failed during manifest load: {}", e),
        })??;

        debug!(
            "Package manifest loaded: {} v{} language={}",
            cloacina_manifest.package.name,
            cloacina_manifest.package.version,
            cloacina_manifest.metadata.language
        );

        // CLOACINA-T-1229: a host that runs no computation graphs refuses a
        // graph package here, before any code of the package runs.
        if let Some(graph_name) = cloacina_manifest.metadata.graph_name.as_deref()
            && let Some(reason) = self.config.no_computation_graphs.as_deref()
        {
            return Err(self
                .refuse_for_host(
                    &metadata,
                    &format!("declares the computation graph '{graph_name}'"),
                    reason,
                )
                .await);
        }
        // CLOACINA-T-1230: a host that runs no packages of this language.
        let language_refusal = match cloacina_manifest.metadata.language.as_str() {
            "rust" => self
                .config
                .no_rust_packages
                .as_deref()
                .map(|r| ("is a Rust package", r)),
            "python" => self
                .config
                .no_python_packages
                .as_deref()
                .map(|r| ("is a Python package", r)),
            _ => None,
        };
        if let Some((what, reason)) = language_refusal {
            return Err(self.refuse_for_host(&metadata, what, reason).await);
        }

        // T-E / COLLIERY-I-0101: deprecation warnings removed; `[[triggers]]` and
        // `package_type` are now hard-errored at deserialization via
        // `#[serde(deny_unknown_fields)]` on `CloacinaMetadata`. The
        // friendly migration message is wrapped at the manifest-load
        // boundary below.

        // CLOACINA-T-1075: a server with no single trust registers the package
        // from the document its compiler stored. Everything above read data
        // only (the archive and its manifest); from here the in-process path
        // opens the library or imports the module, so it is not taken.
        if self.config.package_load_mode == super::PackageLoadMode::MetadataOnly {
            return self
                .load_package_from_document(
                    &metadata,
                    &cloacina_manifest.metadata,
                    created_schedule_ids,
                )
                .await;
        }

        // --- Step 4, 5, 6: language-specific loading ---
        //
        // `compiled_data` is populated by the compiler service for Rust / mixed
        // packages. CLOACINA-T-0905 (multi-arch): prefer THIS host's per-target
        // artifact (compiler `run_per_target` builds into `package_artifacts`)
        // over the primary build — the primary is whatever arch the compiler
        // host runs, which on a mixed fleet is not necessarily ours. Falls back
        // to the primary when no per-target artifact exists (single-arch
        // deployments, where the primary IS the right arch). Hold onto the
        // bytes so the computation-graph step below can reuse them without
        // another DB round-trip.
        let host_triple = crate::fleet::protocol::host_target_triple();
        let per_target_cdylib = self
            .registry
            .get_compiled_data_for_target(&metadata.package_name, &metadata.version, &host_triple)
            .await?;
        // Provenance string woven into load-failure messages so a wrong-arch
        // dlopen failure names WHICH artifact was tried (clear error, not a
        // silent wrong-arch load).
        let artifact_provenance = if per_target_cdylib.is_some() {
            format!("per-target artifact for '{host_triple}'")
        } else {
            format!("primary build (no per-target artifact for '{host_triple}')")
        };
        let rust_cdylib_bytes = match per_target_cdylib {
            Some(bytes) => {
                info!(
                    "Selected per-target cdylib ({} bytes, {}) for {} v{}",
                    bytes.len(),
                    host_triple,
                    metadata.package_name,
                    metadata.version
                );
                Some(bytes)
            }
            None => loaded_workflow.compiled_data.clone(),
        };

        // CLOACINA-T-0554 Phase 2: per-language reactor_names tracking. The
        // earlier pre/post inventory-diff approach didn't work for
        // independently-compiled cdylibs (each fixture/example crate
        // has its own `[workspace]`, so `cloacina-workflow-plugin` is
        // a separate compilation with distinct linker symbols and
        // `inventory::iter` doesn't see entries submitted by the
        // dlopen'd cdylib). For Rust packages we use the FFI metadata
        // directly; for Python we keep the diff path since the scoped
        // Runtime is the authoritative source for that language.
        let mut rust_reactor_names: Vec<String> = Vec::new();
        let pre_load_reactor_names: std::collections::HashSet<String> = self
            .runtime
            .as_ref()
            .map(|rt| rt.reactor_names().into_iter().collect())
            .unwrap_or_default();

        // Schedule ids created during this load accumulate into the
        // caller-provided vec (`created_schedule_ids`) so `load_package`
        // can roll them back if any later step fails (CLOACINA-T-0918).
        let mut triggerless_graph_names: Vec<String> = Vec::new();

        let (task_namespaces, workflow_name, trigger_names, rust_graph_name, reactor_subscriptions) =
            if cloacina_manifest.metadata.language == "rust" {
                // CLOACINA-T-0554 / COLLIERY-I-0101: Rust path now runs the precedence-ordered
                // pipeline. Extract a unified PackageLoadView, then call six
                // step helpers in fixed order.
                let library_data =
                    rust_cdylib_bytes
                        .clone()
                        .ok_or_else(|| RegistryError::RegistrationFailed {
                            message: format!(
                                "Rust package {} v{} has no compiled_data and no per-target \
                             artifact for '{}' — compiler service must produce the cdylib \
                             before the reconciler loads it",
                                metadata.package_name, metadata.version, host_triple
                            ),
                        })?;
                info!(
                    "Loaded compiled cdylib ({} bytes, {}) for {}",
                    library_data.len(),
                    artifact_provenance,
                    metadata.package_name
                );

                // A wrong-arch cdylib dies here (dlopen). Name which artifact was
                // tried so the failure is diagnosable (CLOACINA-T-0905), instead of a
                // bare loader error that reads like corruption.
                let view = match self.build_view_rust(&library_data).await {
                    Ok(view) => view,
                    // CLOACINA-T-1153: the library opened and answered with an
                    // error: the package is refused with the reason.
                    Err(RegistryError::Loader(LoaderError::MetadataExtraction { reason })) => {
                        return Err(self.refuse_graph_load(&metadata, &[], &reason).await);
                    }
                    Err(e) => {
                        return Err(RegistryError::RegistrationFailed {
                            message: format!(
                                "loading {} v{} from {} failed: {} (host triple '{}'; if this is a \
                             wrong-arch cdylib, ensure the per-target compiler covers this arch)",
                                metadata.package_name,
                                metadata.version,
                                artifact_provenance,
                                e,
                                host_triple
                            ),
                        });
                    }
                };
                // CLOACINA-T-1229: a reactor or graph the manifest does not name.
                if let Some(reason) = self.config.no_computation_graphs.as_deref()
                    && let Some(what) = declared_graph_parts(&view)
                {
                    return Err(self.refuse_for_host(&metadata, &what, reason).await);
                }
                rust_reactor_names = view.reactors.iter().map(|r| r.name.clone()).collect();

                // Step 0 (CLOACINA-T-0907): stage the package's BUNDLED constructor
                // providers before anything that may consume them spawns. This used
                // to happen only inside step_load_constructor_nodes (i.e. only for
                // packages with `constructor!` NODES) — but a provider-backed STREAM
                // accumulator (`[[metadata.accumulators]] provider = ..`) consumes a
                // bundled provider from step 3's reactor spawn, with no constructor
                // node in sight. Packages that bundle nothing stage nothing.
                //
                // CLOACINA-T-0925: the staged root is a VALUE now, handed to each step
                // that resolves against it, instead of a process-global the next
                // tenant's concurrent load overwrites.
                let provider_root = self.stage_bundled_providers(&metadata).await?;

                // Step 1: cron triggers — registered through the attached
                // CronWorkflowRegistrar (no-op when none is wired).
                created_schedule_ids.extend(self.step_load_cron_triggers(&metadata, &view).await?);
                // Step 1b: persist poll-trigger schedule rows so the trigger
                // scheduler polls them and they show in the Triggers view (WS-6).
                created_schedule_ids
                    .extend(self.step_persist_poll_schedules(&metadata, &view).await?);
                // Step 2: custom triggers (validated against runtime).
                let mut trigger_names =
                    self.step_load_custom_triggers(&metadata, &view, Some(&library_data))?;
                // Step 2b: triggers that a provider member runs (CLOACINA-T-1292).
                trigger_names.extend(
                    self.step_load_member_triggers(&metadata, &view, provider_root.as_deref())
                        .await?,
                );
                // Step 3: reactors → graph scheduler.
                // CLOACINA-T-1378: a polling accumulator runs its poll
                // function in the package library, so the library is opened
                // before the reactors; step 5 runs the graph in the same one.
                let poll_library =
                    if crate::computation_graph::packaging_bridge::declares_polling_accumulator(
                        &view.reactors,
                        view.graph.as_ref(),
                        &cloacina_manifest.metadata.accumulators,
                    ) {
                        match crate::computation_graph::packaging_bridge::LoadedGraphPlugin::load(
                            &library_data,
                        ) {
                            Ok(plugin) => Some(Arc::new(plugin)),
                            Err(e) => {
                                return Err(self
                                .refuse_graph_load(
                                    &metadata,
                                    &reactor_names_of(&view),
                                    &format!(
                                        "the library of its polling accumulators cannot be opened: {e}"
                                    ),
                                )
                                .await);
                            }
                        }
                    } else {
                        None
                    };
                self.step_load_reactors_from_library(
                    &metadata,
                    &view,
                    &cloacina_manifest.metadata,
                    provider_root.as_deref(),
                    poll_library.as_ref(),
                )
                .await?;
                // Step 4: trigger-less CGs — register FFI adapters for any
                // declared by the cdylib (cross-cdylib inventory doesn't
                // reach the host runtime; close that gap with FFI dispatch
                // through method index 8).
                triggerless_graph_names = self
                    .step_load_triggerless_cgs(&metadata, &view, Some(&library_data))
                    .await?;
                // Step 5: reactor-bound CG → graph scheduler. We do this
                // BEFORE workflow registration so the (newly-supported)
                // workflow→graph dispatch can resolve graph names if it
                // wants to. Order is unchanged for legacy fixtures since
                // their workflows don't reference graphs.
                let rust_graph_name = match self
                    .step_load_reactor_bound_cgs(
                        &metadata,
                        &view,
                        &cloacina_manifest.metadata,
                        |graph| match poll_library.clone() {
                            Some(library) => {
                                crate::computation_graph::packaging_bridge::declaration_from_plugin(
                                    graph,
                                    library,
                                    provider_root.as_deref(),
                                )
                            }
                            None => crate::computation_graph::packaging_bridge::try_build_declaration_from_ffi_in(
                                graph,
                                &library_data,
                                provider_root.as_deref(),
                            ),
                        },
                        provider_root.as_deref(),
                    )
                    .await
                {
                    Ok(name) => name,
                    Err(e) => {
                        // CLOACINA-T-1153: a refused package leaves no
                        // trigger-less graph of step 4 behind.
                        if let Some(runtime) = &self.runtime {
                            for name in &triggerless_graph_names {
                                runtime.unregister_triggerless_graph(name);
                            }
                        }
                        return Err(e);
                    }
                };
                // Step 5b: packaged `constructor!` nodes (CLOACINA-T-0832/T-0836).
                // Resolve each declared constructor node against the package's
                // BUNDLED providers and register it into the runtime registry,
                // BEFORE step 6 builds the workflow — the DAG builder
                // (`create_workflow_from_host_registry_static`) enumerates the
                // registry, so resolved nodes join the topology automatically.
                self.step_load_constructor_nodes(&metadata, &library_data, provider_root.clone())
                    .await?;
                // Step 6: workflows (tasks + workflow + trigger-subscription
                // validation).
                let (task_namespaces, workflow_name, reactor_subscriptions) =
                    self.step_load_workflows(&metadata, &library_data).await?;

                (
                    task_namespaces,
                    workflow_name,
                    trigger_names,
                    rust_graph_name,
                    reactor_subscriptions,
                )
            } else if cloacina_manifest.metadata.language == "python"
                && !cloacina_manifest.metadata.has_computation_graph()
            {
                // Python workflow path — dispatched through the `PythonRuntime`
                // trait. Binaries that register no runtime (e.g. the compiler
                // service) error cleanly here; the server registers an impl
                // at startup.
                debug!("Loading Python package: {}", metadata.package_name);
                // CLOACINA-T-0554 Phase 2: snapshot scoped runtime registries BEFORE
                // the Python import so `build_view_python` can compute the
                // diff (= primitives this package introduced) post-import
                // and feed the unified pipeline helpers.
                let (py_pre_reactor_names, py_pre_trigger_names, py_pre_graph_names) =
                    self.snapshot_runtime_registries();
                let runtime = crate::python_runtime::python_runtime().ok_or_else(|| {
                    RegistryError::RegistrationFailed {
                        message: "Python package {} received but no PythonRuntime is attached \
                              to this process — this binary does not support Python workflows"
                            .replace("{}", &metadata.package_name),
                    }
                })?;

                let staging = work_dir.path().join("python-staging");
                let tenant_id = self.config.default_tenant_id.clone();
                let cloacina_runtime = self.runtime.clone().ok_or_else(|| {
                RegistryError::RegistrationFailed {
                    message: format!(
                        "Python package {} received but the reconciler has no Runtime attached — \
                         Python loads require a scoped Runtime",
                        metadata.package_name
                    ),
                }
            })?;

                // CLOACINA-T-0831: stage the package's bundled constructor providers
                // BEFORE the module import — `cloaca.constructor(...)` calls resolve
                // against the provider search path DURING import. Packages that
                // bundle none stage nothing (`None`).
                let provider_root = self.stage_bundled_providers(&metadata).await?;

                // CLOACINA-T-1073: the dependencies the compiler vendored for
                // this platform, when the registry holds a set for it.
                let vendored_set = self
                    .registry
                    .get_python_vendor(
                        &metadata.package_name,
                        &metadata.version,
                        &cloacina_workflow_plugin::python_env::host_platform(),
                    )
                    .await?;

                let loaded = {
                    let archive_data = loaded_workflow.package_data.clone();
                    let runtime = runtime.clone();
                    let cloacina_runtime = cloacina_runtime.clone();
                    let import_provider_root = provider_root.clone();
                    tokio::task::spawn_blocking(move || {
                        // CLOACINA-T-0925: `cloaca.constructor(..)` runs INSIDE the
                        // module import and cannot take the directory as an argument,
                        // so install it as the ambient scope for the import. The
                        // Python loader carries it onto the import thread it spawns
                        // (the same way it carries ScopedRuntime/ScopedRegistration).
                        #[cfg(feature = "constructors-wasm")]
                        let _provider_scope =
                            crate::registry::loader::ScopedProviderSearch::for_staged_root(
                                import_provider_root,
                            );
                        #[cfg(not(feature = "constructors-wasm"))]
                        let _ = import_provider_root;
                        runtime
                            .load_workflow_package(
                                &archive_data,
                                vendored_set.as_deref(),
                                &staging,
                                &tenant_id,
                                &cloacina_runtime,
                            )
                            .map_err(|e| RegistryError::RegistrationFailed { message: e })
                    })
                    .await
                    .map_err(|e| RegistryError::RegistrationFailed {
                        message: format!("spawn_blocking failed during Python load: {}", e),
                    })??
                };

                // CLOACINA-T-1027: the decorators ran in the import, so the tasks
                // and their pools and requests are known now. Check before any
                // schedule is registered. A refused package leaves no task behind.
                if let Err(refused) = self
                    .check_task_placement(&metadata, &loaded.task_namespaces)
                    .await
                {
                    for ns in &loaded.task_namespaces {
                        cloacina_runtime.unregister_task(ns);
                    }
                    return Err(refused);
                }

                // Python load now routes fully through the unified pipeline.
                // build_view_python walks the scoped Runtime to produce
                // wire-format reactor/trigger/graph metadata; step_load_*
                // helpers consume the view identically to the Rust path.
                let py_view = self.build_view_python(
                    &metadata.package_name,
                    &py_pre_reactor_names,
                    &py_pre_trigger_names,
                    &py_pre_graph_names,
                    &cloacina_manifest.metadata.accumulators,
                );
                // CLOACINA-T-1229: a reactor that only the import declares. The
                // package is refused and what its import registered is removed.
                if let Some(reason) = self.config.no_computation_graphs.as_deref()
                    && let Some(what) = declared_graph_parts(&py_view)
                {
                    for ns in &loaded.task_namespaces {
                        cloacina_runtime.unregister_task(ns);
                    }
                    cloacina_runtime.unregister_workflow(&loaded.workflow_name);
                    for reactor in &py_view.reactors {
                        cloacina_runtime.unregister_reactor(&reactor.name);
                    }
                    for trigger in &py_view.triggers {
                        cloacina_runtime.unregister_trigger(&trigger.name);
                    }
                    return Err(self.refuse_for_host(&metadata, &what, reason).await);
                }
                created_schedule_ids
                    .extend(self.step_load_cron_triggers(&metadata, &py_view).await?);
                created_schedule_ids.extend(
                    self.step_persist_poll_schedules(&metadata, &py_view)
                        .await?,
                );
                let trigger_names = self.step_load_custom_triggers(&metadata, &py_view, None)?;

                // Reactors: route through the unified pipeline helper.
                // build_view_python already produced wire-format reactor
                // metadata by walking the scoped Runtime; step_load_reactors
                // dispatches each into the scheduler via the same idempotent
                // path the Rust pipeline uses. Replaces the old inline
                // `dispatch_runtime_reactors_into_scheduler` call.
                self.step_load_reactors(
                    &metadata,
                    &py_view,
                    &cloacina_manifest.metadata,
                    provider_root.as_deref(),
                )
                .await?;

                info!(
                    "Python package loaded: {} v{} — {} tasks, workflow '{}'",
                    metadata.package_name,
                    metadata.version,
                    loaded.task_namespaces.len(),
                    loaded.workflow_name,
                );

                // Persist the Python task graph (CLOACINA-T-0672). Python packages
                // produce no cdylib, so `mark_build_success` couldn't populate the
                // row's task list — write it here from the scoped Runtime's view so
                // `GET /workflows/{name}` (and the UI DAG) show the tasks the same
                // way Rust packages do. Best-effort: a failure must not abort load.
                let py_task_graph: Vec<(String, Vec<String>)> = loaded
                    .tasks
                    .iter()
                    .map(|n| (n.id.clone(), n.dependencies.clone()))
                    .collect();
                if !py_task_graph.is_empty()
                    && let Err(e) = self
                        .registry
                        .persist_task_graph(metadata.id, py_task_graph)
                        .await
                {
                    warn!(
                        package = %metadata.package_name,
                        error = %e,
                        "failed to persist Python task graph metadata"
                    );
                }

                // CLOACINA-T-1224: the reactor subscriptions on the workflow
                // the import registered.
                let reactor_subscriptions = cloacina_runtime
                    .get_workflow(&loaded.workflow_name)
                    .map(|w| w.reactor_subscriptions().to_vec())
                    .unwrap_or_default();

                (
                    loaded.task_namespaces,
                    Some(loaded.workflow_name),
                    trigger_names,
                    None,
                    reactor_subscriptions,
                )
            } else if cloacina_manifest.metadata.language == "python"
                && cloacina_manifest.metadata.has_computation_graph()
            {
                // Python CG packages: no workflow tasks to register.
                // The CG import happens in step 7 below (Python branch only;
                // Rust CG handled in the unified pipeline above).
                (vec![], None, vec![], None, vec![])
            } else {
                return Err(RegistryError::RegistrationFailed {
                    message: format!(
                        "Unsupported package language '{}' for package {} — only 'rust' and 'python' are supported",
                        cloacina_manifest.metadata.language, metadata.package_name
                    ),
                });
            };

        // --- Step 7: Python computation graph routing ---
        // CLOACINA-T-0554: Rust CG handling moved into the unified pipeline above
        // (`step_load_reactor_bound_cgs`). This step now only handles the
        // Python CG path, which still needs the dedicated PythonRuntime
        // dispatch.
        let graph_name = if rust_graph_name.is_some() {
            rust_graph_name
        } else if cloacina_manifest.metadata.has_computation_graph() {
            if cloacina_manifest.metadata.language == "python" {
                // Python computation graph: dispatch through the
                // `PythonRuntime` trait. Same reasoning as the workflow
                // branch — binaries without Python support error out here
                // instead of trying to run pyo3 they don't link.
                if let (Some(graph_name), Some(entry_module)) = (
                    &cloacina_manifest.metadata.graph_name,
                    &cloacina_manifest.metadata.entry_module,
                ) {
                    // CLOACINA-T-0554 Phase 2: pre-snapshot scoped runtime so the
                    // post-load view can drive cross-package contract
                    // validation through the unified pipeline helpers.
                    let (cg_pre_reactor_names, cg_pre_trigger_names, cg_pre_graph_names) =
                        self.snapshot_runtime_registries();
                    let runtime = crate::python_runtime::python_runtime().ok_or_else(|| {
                        RegistryError::RegistrationFailed {
                            message: format!(
                                "Python CG package {} received but no PythonRuntime \
                                     is attached to this process",
                                metadata.package_name
                            ),
                        }
                    })?;

                    let staging = work_dir.path().join("python-cg-staging");
                    let tenant = self.config.default_tenant_id.clone();
                    let acc_overrides = cloacina_manifest.metadata.accumulators.clone();
                    let gn = graph_name.clone();
                    let em = entry_module.clone();

                    let cloacina_runtime = self.runtime.clone().ok_or_else(|| {
                        RegistryError::RegistrationFailed {
                            message: format!(
                                "Python CG package {} received but the reconciler has no Runtime \
                                 attached — Python loads require a scoped Runtime",
                                metadata.package_name
                            ),
                        }
                    })?;
                    // CLOACINA-T-0925: this branch previously staged NOTHING, so a
                    // Python CG package's provider-backed accumulators resolved
                    // against whatever directory the last load left in the
                    // process global — another tenant's tree in a shared server.
                    // Stage its own bundle and scope the import to it, exactly
                    // like the Python workflow branch above.
                    let cg_provider_root = self.stage_bundled_providers(&metadata).await?;
                    // CLOACINA-T-1073: as the workflow branch above.
                    let cg_vendored_set = self
                        .registry
                        .get_python_vendor(
                            &metadata.package_name,
                            &metadata.version,
                            &cloacina_workflow_plugin::python_env::host_platform(),
                        )
                        .await?;
                    let mut maybe_decl = {
                        let archive_data = loaded_workflow.package_data.clone();
                        let gn_inner = gn.clone();
                        let em_inner = em.clone();
                        let tenant_inner = tenant.clone();
                        let runtime = runtime.clone();
                        let cloacina_runtime = cloacina_runtime.clone();
                        let import_provider_root = cg_provider_root.clone();
                        tokio::task::spawn_blocking(move || {
                            #[cfg(feature = "constructors-wasm")]
                            let _provider_scope =
                                crate::registry::loader::ScopedProviderSearch::for_staged_root(
                                    import_provider_root,
                                );
                            #[cfg(not(feature = "constructors-wasm"))]
                            let _ = import_provider_root;
                            runtime
                                .load_cg_package(
                                    &archive_data,
                                    cg_vendored_set.as_deref(),
                                    &staging,
                                    &tenant_inner,
                                    &gn_inner,
                                    &em_inner,
                                    &acc_overrides,
                                    &cloacina_runtime,
                                )
                                .map_err(|e| RegistryError::RegistrationFailed { message: e })
                        })
                        .await
                        .map_err(|e| {
                            RegistryError::RegistrationFailed {
                                message: format!(
                                    "spawn_blocking failed during Python CG load: {}",
                                    e
                                ),
                            }
                        })??
                    };
                    // CLOACINA-T-1135: the manifest's input strategy, as the
                    // compiler's describe child applies it to the document.
                    if let Some(decl) = maybe_decl.as_mut() {
                        crate::computation_graph::packaging_bridge::apply_manifest_input_strategy(
                            decl,
                            cloacina_manifest.metadata.input_strategy.as_deref(),
                        );
                    }

                    // CLOACINA-T-0554 Phase 2: build the Python view + run the
                    // unified pipeline helpers (cron triggers, custom
                    // triggers, reactors, cross-package contract
                    // validation) BEFORE handing the declaration to
                    // the scheduler. The reactor step replaces the old
                    // inline `dispatch_runtime_reactors_into_scheduler`
                    // call: build_view_python already produced wire-
                    // format reactor metadata from the runtime walk,
                    // so step_load_reactors dispatches it the same way
                    // the Rust pipeline does.
                    let cg_view = self.build_view_python(
                        &metadata.package_name,
                        &cg_pre_reactor_names,
                        &cg_pre_trigger_names,
                        &cg_pre_graph_names,
                        &cloacina_manifest.metadata.accumulators,
                    );
                    let cg_cron_ids = self.step_load_cron_triggers(&metadata, &cg_view).await?;
                    if !cg_cron_ids.is_empty() {
                        created_schedule_ids.extend(cg_cron_ids);
                    }
                    created_schedule_ids.extend(
                        self.step_persist_poll_schedules(&metadata, &cg_view)
                            .await?,
                    );
                    let _ = self.step_load_custom_triggers(&metadata, &cg_view, None)?;
                    // The graph's reactor runs with the graph's strategy
                    // (CLOACINA-T-1135), named by the declaration.
                    let graph_reactor = maybe_decl.as_ref().and_then(|decl| {
                        decl.reactor_name
                            .as_deref()
                            .map(|name| (name, decl.reactor.strategy.clone()))
                    });
                    self.step_load_reactors_with(
                        &metadata,
                        &cg_view,
                        &cloacina_manifest.metadata,
                        cg_provider_root.as_deref(),
                        graph_reactor,
                        None,
                    )
                    .await?;
                    // CLOACINA-T-1153: each error of the graph load fails the
                    // package load, and the version is refused with the reason.
                    //
                    // A Python subscriber's accumulator list is checked by the
                    // scheduler, not here: the import registers no graph in the
                    // Runtime, so the view has none, and `load_graph_in` runs the
                    // reactor contract check against the running upstream
                    // reactor. A list that differs fails it, and the version is
                    // refused below (CLOACINA-T-1270).
                    let cg_reactors = reactor_names_of(&cg_view);
                    let Some(decl) = maybe_decl else {
                        return Err(self
                            .refuse_graph_load(
                                &metadata,
                                &cg_reactors,
                                &format!(
                                    "the import of '{em}' registered no computation graph \
                                     named '{gn}'"
                                ),
                            )
                            .await);
                    };
                    let loaded = {
                        let scheduler_guard = self.graph_scheduler.read().await;
                        match *scheduler_guard {
                            Some(ref scheduler) => scheduler
                                .load_graph_in(decl, cg_provider_root.as_deref())
                                .await
                                .map(|()| true),
                            None => Ok(false),
                        }
                    };
                    match loaded {
                        Ok(true) => info!(
                            "Python computation graph '{}' loaded into ComputationGraphScheduler",
                            gn
                        ),
                        Ok(false) => warn!(
                            "Python computation graph '{}' detected but no \
                             ComputationGraphScheduler configured",
                            gn
                        ),
                        Err(e) => {
                            cloacina_runtime.unregister_computation_graph(&gn);
                            return Err(self
                                .refuse_graph_load(
                                    &metadata,
                                    &cg_reactors,
                                    &graph_load_reason(&gn, &e),
                                )
                                .await);
                        }
                    }

                    info!(
                        "Python computation graph '{}' imported from '{}'",
                        graph_name, entry_module
                    );
                    Some(graph_name.clone())
                } else {
                    return Err(self
                        .refuse_graph_load(
                            &metadata,
                            &[],
                            "its package.toml names a Python computation graph and no \
                             `entry_module`",
                        )
                        .await);
                }
            } else {
                // A Rust package whose `graph_name` names a trigger-less
                // graph: step 4 loaded it, and it has no reactor-bound graph.
                debug!("No reactor-bound computation graph in a Rust package");
                None
            }
        } else {
            None
        };

        // Tasks, workflows, and CGs are registered directly on the Runtime by
        // the Rust + Python load paths above. For Rust cdylib packages we
        // re-seed the Runtime from `inventory` after dlopen — but only
        // for inventory entries from libraries linked into the host
        // process, NOT from independently-compiled cdylibs. Each
        // packaged crate has its own `cloacina-workflow-plugin`
        // compilation with distinct linker symbols, so its
        // `inventory::submit!` entries never reach the host's
        // `inventory::iter`. The cross-cdylib path for triggers /
        // trigger-less graphs / reactors goes through the FFI bridges
        // (CLOACINA-T-0553 follow-ups: `step_load_custom_triggers`,
        // `step_load_triggerless_cgs`, `step_load_reactors`). This
        // re-seed only catches late host-side submissions and is a
        // no-op for the typical packaged-cdylib case.
        // Python packages register through the thread-local scope and
        // don't need this re-seed.
        if let Some(runtime) = &self.runtime
            && cloacina_manifest.metadata.language == "rust"
        {
            runtime.seed_from_inventory();
        }

        // CLOACINA-T-0554 Phase 2: track reactors this package owns. Rust path
        // uses FFI metadata (cross-cdylib safe). Python path uses the
        // pre/post `Runtime::reactor_names()` diff (works because the
        // scoped Runtime is the authoritative registry for Python).
        let reactor_names: Vec<String> = if cloacina_manifest.metadata.language == "rust" {
            rust_reactor_names
        } else {
            let post_load_reactor_names: std::collections::HashSet<String> = self
                .runtime
                .as_ref()
                .map(|rt| rt.reactor_names().into_iter().collect())
                .unwrap_or_default();
            post_load_reactor_names
                .difference(&pre_load_reactor_names)
                .cloned()
                .collect()
        };

        // CLOACINA-T-1224: the reactor subscriptions the workflow declares,
        // last, so a load that fails before here writes none.
        self.step_write_reactor_subscriptions(
            &metadata,
            workflow_name.as_deref(),
            &reactor_subscriptions,
        )
        .await?;

        // Track the loaded package state
        let package_state = PackageState {
            metadata: metadata.clone(),
            task_namespaces,
            workflow_name,
            trigger_names,
            graph_name,
            reactor_names,
            cron_schedule_ids: created_schedule_ids.clone(),
            triggerless_graph_names,
        };

        self.record_task_versions(&package_state);
        let mut loaded_packages = self.loaded_packages.write().await;
        loaded_packages.insert(metadata.id, package_state);
        drop(loaded_packages);

        Ok(())
    }

    /// Records in the runtime the package version of each task of a loaded
    /// package (CLOACINA-T-1137). The in-process executor pins an execution
    /// to that version. It fails a later task of the execution when the
    /// runtime holds a different version.
    pub(super) fn record_task_versions(&self, state: &PackageState) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        // CLOACINA-T-1230: with no package row, no version is recorded, and
        // an execution runs the loaded tasks unpinned.
        if !self.registry.keeps_package_rows() {
            return;
        }
        for ns in &state.task_namespaces {
            runtime.set_task_version(
                ns.clone(),
                crate::runtime::LoadedTaskVersion {
                    package_id: state.metadata.id,
                    version: state.metadata.version.clone(),
                },
            );
        }
    }

    /// Unloads a package from the global registries.
    ///
    /// The unload runs in the REVERSE order of the load
    /// (workflows → graphs → reactors → triggers → tasks). With this order,
    /// the bound-subscriber guard in `unload_reactor` works when an operator
    /// removes a publisher package that still has bound subscribers. The
    /// workflow and graph steps run first. The reactor step refuses if a
    /// subscriber of a different package remains, and the unload returns that refusal.
    pub(super) async fn unload_package(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<(), RegistryError> {
        debug!("Unloading package: {}", package_id);

        // Get the package state to know what to unload
        let mut loaded_packages = self.loaded_packages.write().await;
        let package_state =
            loaded_packages
                .remove(&package_id)
                .ok_or_else(|| RegistryError::PackageNotFound {
                    package_name: package_id.to_string(),
                    version: "unknown".to_string(),
                })?;
        drop(loaded_packages);
        self.loaded_signatures.write().await.remove(&package_id);

        // --- Step 1 (reverse): workflows ---
        // Drop the workflow registration so future executions can't kick
        // off new runs of this package's workflow.
        if let Some(runtime) = &self.runtime
            && let Some(workflow_name) = &package_state.workflow_name
        {
            runtime.unregister_workflow(workflow_name);
        }
        // CLOACINA-T-1224: its package reactor subscriptions go at the end of
        // the pass, unless a package loaded in the pass holds the workflow.
        if let Some(workflow_name) = &package_state.workflow_name {
            self.unloaded_subscription_workflows
                .lock()
                .await
                .push(workflow_name.clone());
        }

        // --- Step 2a (reverse): trigger-less graphs registered via FFI ---
        // These come out before reactor-bound CGs since workflow tasks
        // that invoke them have already been deregistered in step 1.
        if let Some(runtime) = &self.runtime {
            for name in &package_state.triggerless_graph_names {
                runtime.unregister_triggerless_graph(name);
            }
        }

        // --- Step 2 (reverse): computation graphs ---
        // Unbind the graph from its reactor (a no-op for trigger-less or
        // bundled-form graphs). For bundled-form, `unload_graph` ALSO
        // tears the reactor down if this was the last subscriber — that
        // path is preserved here for back-compat. Cross-package
        // subscribers leave the upstream reactor intact; the reactor's
        // own owning package tears it down in step 3.
        // CLOACINA-T-1317: reactors that run on agents were never loaded
        // into the scheduler. The host takes this package out of them.
        let hosted = self.reactor_host.is_some()
            && self.config.package_load_mode == super::PackageLoadMode::MetadataOnly;
        if hosted
            && (package_state.graph_name.is_some() || !package_state.reactor_names.is_empty())
            && let Some(host) = &self.reactor_host
            && let Err(e) = host
                .remove_package(
                    &self.config.default_tenant_id,
                    &package_state.metadata.package_name,
                )
                .await
        {
            warn!(
                "Failed to take package {} out of the graph runner: {}",
                package_state.metadata.package_name, e
            );
        }
        if let Some(graph_name) = &package_state.graph_name {
            if let Some(runtime) = &self.runtime {
                runtime.unregister_computation_graph(graph_name);
            }
            let scheduler_guard = self.graph_scheduler.read().await;
            if !hosted
                && let Some(ref scheduler) = *scheduler_guard
                && let Err(e) = scheduler
                    .unload_graph(graph_name, self.tenant_scope())
                    .await
            {
                warn!("Failed to unload computation graph '{}': {}", graph_name, e);
            }
        }

        // --- Step 3 (reverse): reactors owned by THIS package ---
        // Iterate the reactors this package introduced and tear each
        // one down at both layers:
        // 1. Scheduler-side: stop the running reactor task + accumulators,
        //    deregister endpoint-registry keys. The CLOACINA-T-0544 M4 guard inside
        //    `unload_reactor` rejects when any cross-package subscriber is
        //    still bound; we surface the first such rejection as the
        //    unload's overall error so operators get a clean signal that
        //    they need to unload subscribers first.
        // 2. Runtime-side: drop the reactor constructor from the global
        //    `Runtime` registry. Without this, hot-reloading the same
        //    package leaves a stale constructor entry; over many reload
        //    cycles in a long-lived daemon this leaks (CLOACINA-T-0564).
        let mut reactor_unload_error: Option<String> = None;
        let mut scheduler_unloaded_reactors: Vec<String> = Vec::new();
        if !package_state.reactor_names.is_empty() && !hosted {
            let scheduler_guard = self.graph_scheduler.read().await;
            if let Some(ref scheduler) = *scheduler_guard {
                for reactor_name in &package_state.reactor_names {
                    match scheduler
                        .unload_reactor(reactor_name, self.tenant_scope())
                        .await
                    {
                        Ok(()) => {
                            debug!(
                                "Reactor '{}' unloaded for package {}",
                                reactor_name, package_state.metadata.package_name
                            );
                            scheduler_unloaded_reactors.push(reactor_name.clone());
                        }
                        Err(e) => {
                            // Bundled-form CG packages: the reactor was
                            // already torn down by `unload_graph` above
                            // when this package was the last subscriber.
                            // Treat "not loaded" as a clean no-op — and
                            // still drop the runtime constructor below.
                            if e.contains("not loaded") {
                                scheduler_unloaded_reactors.push(reactor_name.clone());
                                continue;
                            }
                            warn!(
                                "Failed to unload reactor '{}' from package {}: {}",
                                reactor_name, package_state.metadata.package_name, e
                            );
                            if reactor_unload_error.is_none() {
                                // CLOACINA-T-1242: drop the scheduler's
                                // advice; this one says what to do with
                                // packages.
                                let detail = e
                                    .strip_suffix(
                                        crate::computation_graph::scheduler::ComputationGraphScheduler::UNBIND_ADVICE,
                                    )
                                    .unwrap_or(&e);
                                reactor_unload_error = Some(format!(
                                    "package '{}' owns reactor '{}' which has bound subscribers \
                                     from another package: {}; unload subscribers first",
                                    package_state.metadata.package_name, reactor_name, detail
                                ));
                            }
                        }
                    }
                }
            }
        }
        // Drop reactor constructors from the Runtime registry for every
        // reactor whose scheduler-side teardown succeeded (or was a clean
        // no-op). Reactors blocked by bound subscribers stay registered;
        // the next unload attempt will try again once subscribers unbind.
        if let Some(runtime) = &self.runtime {
            for reactor_name in &scheduler_unloaded_reactors {
                runtime.unregister_reactor(reactor_name);
            }
        }

        // --- Step 4 (reverse): triggers ---
        // Custom-poll triggers come out of the runtime registry; cron
        // schedules go back through the attached CronWorkflowRegistrar
        // (mirroring the load step). A missing registrar here is a
        // best-effort no-op — if it wasn't there at load time, nothing
        // to deregister either.
        if let Some(runtime) = &self.runtime {
            for trigger_name in &package_state.trigger_names {
                runtime.unregister_trigger(trigger_name);
            }
        }
        if !package_state.cron_schedule_ids.is_empty() {
            if let Some(registrar) = self.cron_registrar.as_ref() {
                for schedule_id in &package_state.cron_schedule_ids {
                    if let Err(e) = registrar.unregister_cron_workflow(schedule_id).await {
                        warn!(
                            "Failed to drop cron schedule '{}' for package {}: {}",
                            schedule_id, package_state.metadata.package_name, e
                        );
                    }
                }
            } else {
                warn!(
                    "Package {} owns {} cron schedule(s) but no registrar is attached \
                     for unload — schedules may stay live in the DB",
                    package_state.metadata.package_name,
                    package_state.cron_schedule_ids.len()
                );
            }
        }

        // --- Step 5 (reverse): tasks (drops the cdylib via task registrar) ---
        // Always run this step so the dlopen handle gets dropped even if
        // an earlier step warned. Reactor-only packages that fail to
        // unload due to bound subscribers will be rejected below; the
        // task registrar drop is harmless either way.
        if let Some(runtime) = &self.runtime {
            for ns in &package_state.task_namespaces {
                runtime.unregister_task(ns);
            }
        }
        let package_id_str = package_id.to_string();
        self.task_registrar
            .unregister_package_tasks(&package_id_str)
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!("Failed to unregister package tasks: {}", e),
            })?;

        if let Some(msg) = reactor_unload_error {
            // CLOACINA-T-0918: a REJECTED unload must not drop tracking. We
            // removed the PackageState up front; if we return here without
            // restoring it, the next reconcile cycle sees nothing to unload
            // and the guard-blocked reactor runs forever as an untracked
            // ghost. Re-insert a residual state carrying exactly what
            // remains loaded (the reactors the bound-subscriber guard
            // refused) so the next cycle retries the unload once the
            // subscribers unbind. Everything torn down above stays torn
            // down — the residual state reflects that.
            let remaining_reactors: Vec<String> = package_state
                .reactor_names
                .iter()
                .filter(|n| !scheduler_unloaded_reactors.contains(*n))
                .cloned()
                .collect();
            let residual = PackageState {
                metadata: package_state.metadata.clone(),
                task_namespaces: Vec::new(),
                workflow_name: None,
                trigger_names: Vec::new(),
                graph_name: None,
                reactor_names: remaining_reactors,
                cron_schedule_ids: Vec::new(),
                triggerless_graph_names: Vec::new(),
            };
            let mut loaded_packages = self.loaded_packages.write().await;
            loaded_packages.insert(package_id, residual);
            drop(loaded_packages);
            return Err(RegistryError::RegistrationFailed { message: msg });
        }

        info!(
            "Unloaded package: {} v{}",
            package_state.metadata.package_name, package_state.metadata.version
        );

        Ok(())
    }

    /// Registers the tasks of a package in the global task registry.
    pub(super) async fn register_package_tasks(
        &self,
        metadata: &WorkflowMetadata,
        package_data: &[u8],
    ) -> Result<Vec<TaskNamespace>, RegistryError> {
        debug!(
            "Loading tasks for package: {} v{}",
            metadata.package_name, metadata.version
        );

        // Extract metadata from the .so file using PackageLoader
        let package_metadata = self
            .package_loader
            .extract_metadata(package_data)
            .await
            .map_err(RegistryError::Loader)?;

        debug!(
            "Package {} contains {} tasks",
            package_metadata.package_name,
            package_metadata.tasks.len()
        );

        // Register tasks using TaskRegistrar
        let package_id = metadata.id.to_string();
        let tenant_id = Some(self.config.default_tenant_id.as_str());

        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: format!(
                    "Rust package {} received but the reconciler has no Runtime attached — \
                     Rust loads require a scoped Runtime",
                    metadata.package_name
                ),
            })?;

        let task_namespaces = self
            .task_registrar
            .register_package_tasks(
                &package_id,
                package_data,
                &package_metadata,
                tenant_id,
                runtime,
            )
            .await
            .map_err(RegistryError::Loader)?;

        info!(
            "Successfully registered {} tasks for package {} v{}",
            task_namespaces.len(),
            metadata.package_name,
            metadata.version
        );

        Ok(task_namespaces)
    }

    /// Registers the workflows of a package in the global workflow registry.
    pub(super) async fn register_package_workflows(
        &self,
        metadata: &WorkflowMetadata,
        package_data: &[u8],
    ) -> Result<Option<String>, RegistryError> {
        debug!(
            "Loading workflows for package: {} v{}",
            metadata.package_name, metadata.version
        );

        // Extract metadata from the .so file using PackageLoader
        let package_metadata = self
            .package_loader
            .extract_metadata(package_data)
            .await
            .map_err(RegistryError::Loader)?;

        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: format!(
                    "Rust package {} received but the reconciler has no Runtime attached — \
                     Rust loads require a scoped Runtime",
                    metadata.package_name
                ),
            })?;

        // Check if package has tasks (which means it has a workflow since it was compiled with the macro)
        if !package_metadata.tasks.is_empty() {
            debug!(
                "Package {} has {} tasks - workflow exists since it compiled with the unified `cloacina::package!()` shell macro",
                metadata.package_name,
                package_metadata.tasks.len()
            );

            // Extract the workflow name from the package metadata.
            // The workflow name comes from the #[workflow(name = "...")] macro and
            // is now carried directly on PackageMetadata.workflow_name (sourced
            // from the cdylib's PackageTasksMetadata). Prefer it so the name we
            // register the workflow under in the runner matches exactly what the
            // API exposes and the UI executes by (CLOACINA-T-0671). Fall back to
            // the legacy template-parsing path for metadata predating the field.
            let workflow_name = if !package_metadata.workflow_name.is_empty() {
                package_metadata.workflow_name.clone()
            } else if let Some(first_task) = package_metadata.tasks.first() {
                // Legacy fallback: extract workflow name from namespaced_id_template
                let template = &first_task.namespaced_id_template;
                debug!("Parsing workflow_name from template: '{}'", template);

                // Split by "::" and extract the workflow_id part (3rd component)
                let parts: Vec<&str> = template.split("::").collect();
                if parts.len() >= 3 {
                    let workflow_part = parts[2];
                    // Handle both {workflow} placeholder and actual workflow_id
                    if workflow_part == "{workflow}" {
                        // This is a template, need to look up actual workflow_id from registered tasks
                        let mut found_id = None;
                        for namespace in runtime.task_namespaces() {
                            if namespace.package_name == metadata.package_name
                                && namespace.tenant_id == self.config.default_tenant_id
                            {
                                debug!(
                                    "Found registered task with workflow_id: '{}'",
                                    namespace.workflow_id
                                );
                                found_id = Some(namespace.workflow_id.clone());
                                break;
                            }
                        }
                        // Use found ID or fallback
                        found_id.unwrap_or_else(|| metadata.package_name.clone())
                    } else {
                        // This is the actual workflow_id
                        workflow_part.to_string()
                    }
                } else {
                    debug!("Template format unexpected, using package name as fallback");
                    metadata.package_name.clone()
                }
            } else {
                debug!("No tasks in package metadata, using package name as fallback");
                metadata.package_name.clone()
            };

            debug!(
                "Using workflow_name '{}' for workflow registration",
                workflow_name
            );

            self.register_workflow_of_package(metadata, &workflow_name)?;
            Ok(Some(workflow_name))
        } else {
            debug!(
                "Package {} has no workflow data - registering as task-only package",
                metadata.package_name
            );
            Ok(None)
        }
    }

    /// Registers the workflow `workflow_name` of a package. The runtime makes
    /// the workflow from the tasks of the package at each request. Register
    /// the tasks first.
    pub(super) fn register_workflow_of_package(
        &self,
        metadata: &WorkflowMetadata,
        workflow_name: &str,
    ) -> Result<(), RegistryError> {
        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: format!(
                    "package {} received but the reconciler has no Runtime attached",
                    metadata.package_name
                ),
            })?;
        let workflow_name = workflow_name.to_string();

        // Use the actual package name from metadata — the namespaced_id_template
        // contains unresolved placeholders like {pkg} that don't match registered tasks
        let task_package_name = metadata.package_name.clone();

        debug!(
            "Using task_package_name '{}' for task lookup",
            task_package_name
        );

        // Create the workflow directly using the runtime-scoped task registry
        // (avoid FFI isolation issues).
        let _workflow = self.create_workflow_from_host_registry(
            &task_package_name, // Use the correct package name from task metadata
            &workflow_name,
            &self.config.default_tenant_id,
        )?;

        // Register workflow constructor on the runtime so it recreates the
        // workflow from the runtime's task registry each time.
        let workflow_name_for_closure = workflow_name.clone();
        let package_name_for_closure = task_package_name.clone();
        let workflow_name_for_closure_static = workflow_name.clone();
        let tenant_id_for_closure = self.config.default_tenant_id.clone();
        let runtime_for_closure: Arc<Runtime> = runtime.clone();

        // CLOACINA-T-0924: attribute the registration to this package so a
        // SECOND package claiming the same workflow name inside the same
        // tenant is a loud load-time rejection instead of a silent
        // overwrite. (Same package re-registering still replaces — the
        // package-reload path depends on it.)
        let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
        runtime
            .try_register_workflow(&owner, workflow_name.clone(), move || {
                debug!(
                    "Creating workflow instance for {} using runtime registry",
                    workflow_name_for_closure
                );

                // Recreate the workflow from the runtime task registry each time
                match Self::create_workflow_from_host_registry_static(
                    &runtime_for_closure,
                    &package_name_for_closure,
                    &workflow_name_for_closure_static,
                    &tenant_id_for_closure,
                ) {
                    Ok(workflow) => workflow,
                    Err(e) => {
                        error!("Failed to create workflow from runtime registry: {}", e);
                        // Fallback to empty workflow
                        crate::workflow::Workflow::new(&workflow_name_for_closure)
                    }
                }
            })
            .map_err(|e| RegistryError::RegistrationFailed {
                message: e.to_string(),
            })?;

        info!(
            "Registered workflow '{}' for package {} v{}",
            workflow_name, metadata.package_name, metadata.version
        );
        Ok(())
    }

    /// Makes a workflow from the task registry of the runtime scope, so the FFI isolation does not apply.
    pub(super) fn create_workflow_from_host_registry(
        &self,
        package_name: &str,
        workflow_name: &str,
        tenant_id: &str,
    ) -> Result<crate::workflow::Workflow, RegistryError> {
        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: "create_workflow_from_host_registry called without a Runtime attached"
                    .to_string(),
            })?;
        Self::create_workflow_from_host_registry_static(
            runtime,
            package_name,
            workflow_name,
            tenant_id,
        )
    }

    /// The static form of `create_workflow_from_host_registry`, for use in closures.
    pub(super) fn create_workflow_from_host_registry_static(
        runtime: &Arc<Runtime>,
        package_name: &str,
        workflow_name: &str,
        tenant_id: &str,
    ) -> Result<crate::workflow::Workflow, RegistryError> {
        // Create workflow and add registered tasks from the runtime task registry
        let mut workflow = crate::workflow::Workflow::new(workflow_name);
        workflow.set_tenant(tenant_id);
        workflow.set_package(package_name);

        let mut found_tasks = 0;
        for namespace in runtime.task_namespaces() {
            // Only include tasks from this package, workflow, and tenant
            if namespace.package_name == package_name
                && namespace.workflow_id == workflow_name
                && namespace.tenant_id == tenant_id
            {
                let task = runtime.get_task(&namespace).ok_or_else(|| {
                    RegistryError::RegistrationFailed {
                        message: format!(
                            "Task {} vanished from runtime registry between enumeration and lookup",
                            namespace
                        ),
                    }
                })?;
                // CLOACINA-T-1045: each task of a package carries the
                // declared priority of its workflow.
                if let Some(priority) = task.placement().workflow_priority {
                    workflow.set_priority(priority);
                }
                workflow
                    .add_task(task)
                    .map_err(|e| RegistryError::RegistrationFailed {
                        message: format!(
                            "Failed to add task {} to workflow: {:?}",
                            namespace.task_id, e
                        ),
                    })?;
                found_tasks += 1;
            }
        }

        debug!(
            "Created workflow '{}' with {} tasks from runtime registry",
            workflow_name, found_tasks
        );

        // Validate and finalize the workflow
        workflow
            .validate()
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!("Workflow validation failed: {:?}", e),
            })?;

        Ok(workflow.finalize())
    }

    /// Validates that the runtime holds each trigger that `#[workflow(triggers = [...])]`
    /// names. It returns an error if a name is missing. Those triggers cannot
    /// start the workflow of the package, and the name probably has a typo.
    ///
    /// Returns the reactors that the workflow subscribes to (CLOACINA-T-1224).
    /// The load writes them as its last step.
    pub(super) async fn validate_workflow_trigger_subscriptions(
        &self,
        metadata: &WorkflowMetadata,
        package_data: &[u8],
    ) -> Result<Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>, RegistryError> {
        let package_metadata = self
            .package_loader
            .extract_metadata(package_data)
            .await
            .map_err(RegistryError::Loader)?;
        let reactor_subscriptions = package_metadata.workflow_reactor_subscriptions.clone();

        if package_metadata.workflow_triggers.is_empty() {
            return Ok(reactor_subscriptions);
        }

        let Some(runtime) = self.runtime.as_ref() else {
            warn!(
                "Package {} v{} declares workflow trigger subscriptions but the reconciler has no \
                 Runtime attached",
                metadata.package_name, metadata.version
            );
            return Ok(reactor_subscriptions);
        };

        let mut missing: Vec<String> = Vec::new();
        for trigger_name in &package_metadata.workflow_triggers {
            if runtime.get_trigger(trigger_name).is_none() {
                missing.push(trigger_name.clone());
            }
        }

        if !missing.is_empty() {
            return Err(RegistryError::RegistrationFailed {
                message: format!(
                    "Package {} v{} declares `#[workflow(triggers = [...])]` referencing \
                     trigger(s) not registered in this runtime: {:?}. Ensure the package \
                     declaring those triggers is loaded first, or remove the typo.",
                    metadata.package_name, metadata.version, missing
                ),
            });
        }

        info!(
            "Package {} v{}: validated {} workflow trigger subscription(s)",
            metadata.package_name,
            metadata.version,
            package_metadata.workflow_triggers.len()
        );
        Ok(reactor_subscriptions)
    }

    /// The last step of each load (CLOACINA-T-1224). It makes the package
    /// subscription rows of the workflow equal to the set that it declares, in
    /// the tenant of the reconciler. An empty set removes the rows of an earlier
    /// version. A condition that fails the check fails the load, and the error
    /// names the workflow. With no registrar, the step only logs a declaration.
    pub(super) async fn step_write_reactor_subscriptions(
        &self,
        metadata: &WorkflowMetadata,
        workflow_name: Option<&str>,
        declared: &[cloacina_workflow_plugin::ReactorSubscriptionDecl],
    ) -> Result<(), RegistryError> {
        let Some(workflow_name) = workflow_name else {
            if !declared.is_empty() {
                warn!(
                    "Package {} v{} declares {} reactor subscription(s) but has no workflow",
                    metadata.package_name,
                    metadata.version,
                    declared.len()
                );
            }
            return Ok(());
        };
        let Some(registrar) = self.subscription_registrar.as_ref() else {
            if !declared.is_empty() {
                warn!(
                    "Package {} v{}: workflow '{}' declares {} reactor subscription(s) but no \
                     subscription registrar is attached; they are not written",
                    metadata.package_name,
                    metadata.version,
                    workflow_name,
                    declared.len()
                );
            }
            return Ok(());
        };
        registrar
            .replace_package_subscriptions(workflow_name, &self.config.default_tenant_id, declared)
            .await
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!(
                    "Package {} v{}: the reactor subscriptions of workflow '{}' were not \
                     written: {}",
                    metadata.package_name, metadata.version, workflow_name, e
                ),
            })?;
        if !declared.is_empty() {
            info!(
                "Package {} v{}: workflow '{}' subscribes to reactor(s) {:?}",
                metadata.package_name,
                metadata.version,
                workflow_name,
                declared
                    .iter()
                    .map(|d| d.reactor.as_str())
                    .collect::<Vec<_>>()
            );
        }
        Ok(())
    }

    // ========================================================================
    // CLOACINA-T-0554 — Precedence-ordered load pipeline.
    //
    // Six steps in fixed order: cron triggers → custom triggers → reactors
    // → trigger-less CGs → reactor-bound CGs → workflows. Each helper is
    // language-agnostic: it consumes a `PackageLoadView` produced by
    // a per-language metadata-extraction adapter. Both Rust and Python
    // adapters are wired today.
    // ========================================================================

    /// Takes a snapshot of the reactor, trigger and computation graph names
    /// of the scoped Runtime. The Python load paths take it before the import.
    /// After the import registers into the same Runtime, `build_view_python`
    /// computes the difference: the primitives that this package added.
    /// With no Runtime, it returns three empty sets `(reactor, trigger, graph)`,
    /// and the callers then compute no difference.
    fn snapshot_runtime_registries(
        &self,
    ) -> (
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
    ) {
        let rt = match self.runtime.as_ref() {
            Some(rt) => rt,
            None => return Default::default(),
        };
        (
            rt.reactor_names().into_iter().collect(),
            rt.trigger_names().into_iter().collect(),
            rt.computation_graph_names().into_iter().collect(),
        )
    }

    /// Makes a `PackageLoadView` from a scoped Python Runtime and the snapshots
    /// of its reactor, trigger and graph names from before the load. The
    /// difference gives the primitives that this package added. The function
    /// walks the runtime to make wire-format metadata, in the same shape that
    /// `build_view_rust` makes from the FFI calls (CLOACINA-T-0554 Phase 2).
    pub(super) fn build_view_python(
        &self,
        package_name: &str,
        pre_reactor_names: &std::collections::HashSet<String>,
        pre_trigger_names: &std::collections::HashSet<String>,
        pre_graph_names: &std::collections::HashSet<String>,
        accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
    ) -> PackageLoadView {
        let runtime = match self.runtime.as_ref() {
            Some(rt) => rt,
            None => {
                return PackageLoadView {
                    triggers: vec![],
                    reactors: vec![],
                    graph: None,
                };
            }
        };

        // CLOACINA-T-1074: the walk of the runtime is one shared function, so
        // the compiler's describe child reads a Python package the same way.
        let view = crate::registry::package_description::python_load_view(
            runtime,
            package_name,
            pre_reactor_names,
            pre_trigger_names,
            pre_graph_names,
            accumulator_overrides,
        );
        PackageLoadView {
            triggers: view.triggers,
            reactors: view.reactors,
            graph: view.graph,
        }
    }

    /// Makes a `PackageLoadView` from a Rust cdylib, through fidius FFI.
    pub(super) async fn build_view_rust(
        &self,
        library_data: &[u8],
    ) -> Result<PackageLoadView, RegistryError> {
        let triggers = self
            .package_loader
            .extract_trigger_metadata(library_data)
            .await
            .map_err(RegistryError::Loader)
            .unwrap_or_default();

        // CLOACINA-T-1153: a library that cannot give its reactors or its
        // graph fails the load; it is not loaded without them.
        let reactors = self
            .package_loader
            .extract_reactor_metadata(library_data)
            .await
            .map_err(RegistryError::Loader)?;

        let graph = self
            .package_loader
            .extract_graph_metadata(library_data)
            .await
            .map_err(RegistryError::Loader)?;

        Ok(PackageLoadView {
            triggers,
            reactors,
            graph,
        })
    }

    /// Load step 1: cron triggers (the entries with `cron_expression.is_some()`).
    ///
    /// With an attached `CronWorkflowRegistrar`, the step makes a schedule for
    /// each cron entry. The schedule IDs go into `PackageState::cron_schedule_ids`,
    /// so the unload can delete them. With no registrar, the step logs one
    /// warning for the package and returns an empty Vec.
    pub(super) async fn step_load_cron_triggers(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
    ) -> Result<Vec<String>, RegistryError> {
        let cron_entries: Vec<&cloacina_workflow_plugin::TriggerPackageMetadata> = view
            .triggers
            .iter()
            .filter(|t| t.cron_expression.is_some())
            .collect();
        if cron_entries.is_empty() {
            return Ok(Vec::new());
        }

        let Some(registrar) = self.cron_registrar.as_ref() else {
            warn!(
                "Package {} v{}: {} cron trigger(s) declared but no CronWorkflowRegistrar \
                 attached to the reconciler — cron schedules will NOT fire (this binary \
                 must wire `with_cron_registrar` to support packaged cron triggers)",
                metadata.package_name,
                metadata.version,
                cron_entries.len()
            );
            return Ok(Vec::new());
        };

        let mut schedule_ids = Vec::new();
        for t in cron_entries {
            let expr = t
                .cron_expression
                .as_deref()
                .expect("cron_expression presence already filtered");
            // Register the schedule against the trigger's TARGET workflow (its
            // `#[trigger(on = "...")]` binding), NOT the trigger's own name —
            // the cron scheduler executes `workflow_name` directly. Falls back
            // to `t.name` for older package metadata that predates the
            // `workflow_name` field. (CLOACINA-T-0669)
            let target_workflow = if t.workflow_name.is_empty() {
                t.name.as_str()
            } else {
                t.workflow_name.as_str()
            };
            // The schedule runs in the trigger's own timezone
            // (`#[trigger(timezone = "...")]`, CLOACINA-T-1019). A trigger
            // that names none runs in UTC, so behavior is deterministic
            // across hosts.
            let timezone = t.timezone.as_deref().unwrap_or("UTC");
            // What the trigger declares for its schedule (CLOACINA-T-1020).
            // A value that is not a policy fails this one registration.
            let options = match crate::models::schedule::CronScheduleOptions::from_declared(
                t.catchup_policy.as_deref(),
                t.max_active_runs,
            ) {
                Ok(options) => options,
                Err(e) => {
                    warn!(
                        "Package {} v{}: cron trigger '{}' for workflow '{}' is not registered: {}",
                        metadata.package_name, metadata.version, t.name, target_workflow, e
                    );
                    continue;
                }
            };
            match registrar
                .register_cron_workflow_with_options(target_workflow, expr, timezone, &options)
                .await
            {
                Ok(id) => {
                    info!(
                        "Package {} v{}: registered cron schedule for workflow '{}' \
                         (trigger '{}', cron='{}', timezone='{}', id={})",
                        metadata.package_name,
                        metadata.version,
                        target_workflow,
                        t.name,
                        expr,
                        timezone,
                        id
                    );
                    schedule_ids.push(id);
                }
                Err(e) => {
                    warn!(
                        "Package {} v{}: failed to register cron schedule for workflow '{}' \
                         (trigger '{}', cron='{}', timezone='{}'): {}",
                        metadata.package_name,
                        metadata.version,
                        target_workflow,
                        t.name,
                        expr,
                        timezone,
                        e
                    );
                }
            }
        }
        Ok(schedule_ids)
    }

    /// Load step 1b: stores `trigger`-type schedule rows for custom-poll
    /// (non-cron) triggers (COLLIERY-I-0123 / WS-6).
    ///
    /// `step_load_custom_triggers` registers the in-memory `Trigger` impl. But
    /// the trigger scheduler polls from `get_enabled_triggers()`, which reads
    /// the `schedules` rows. The Triggers read API lists the same rows. So this
    /// step makes the schedule row through the attached `CronWorkflowRegistrar`,
    /// as `step_load_cron_triggers` does. The IDs go into
    /// `PackageState::cron_schedule_ids`, because the unload deletes cron rows
    /// and poll rows by id. With no registrar, the step logs a warning and does nothing.
    pub(super) async fn step_persist_poll_schedules(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
    ) -> Result<Vec<String>, RegistryError> {
        let poll_entries: Vec<&cloacina_workflow_plugin::TriggerPackageMetadata> = view
            .triggers
            .iter()
            .filter(|t| t.cron_expression.is_none())
            .collect();
        if poll_entries.is_empty() {
            return Ok(Vec::new());
        }

        let Some(registrar) = self.cron_registrar.as_ref() else {
            warn!(
                "Package {} v{}: {} poll trigger(s) declared but no CronWorkflowRegistrar \
                 attached — poll triggers will NOT be scheduled or appear in the Triggers view",
                metadata.package_name,
                metadata.version,
                poll_entries.len()
            );
            return Ok(Vec::new());
        };

        let mut schedule_ids = Vec::new();
        for t in poll_entries {
            // Bind the schedule to the trigger's TARGET workflow (its
            // `#[trigger(on = "...")]`), falling back to the trigger's own
            // name for older metadata — same convention as the cron path.
            let target_workflow = if t.workflow_name.is_empty() {
                t.name.as_str()
            } else {
                t.workflow_name.as_str()
            };
            let poll_ms = parse_humantime_duration(&t.poll_interval)
                .unwrap_or_else(|| std::time::Duration::from_secs(60))
                .as_millis()
                .min(i32::MAX as u128) as i32;
            match registrar
                .register_poll_trigger(&t.name, target_workflow, poll_ms, t.allow_concurrent)
                .await
            {
                Ok(id) => {
                    info!(
                        "Package {} v{}: registered poll-trigger schedule for workflow '{}' \
                         (trigger '{}', poll={}ms, id={})",
                        metadata.package_name,
                        metadata.version,
                        target_workflow,
                        t.name,
                        poll_ms,
                        id
                    );
                    schedule_ids.push(id);
                }
                Err(e) => {
                    warn!(
                        "Package {} v{}: failed to register poll-trigger schedule for '{}': {}",
                        metadata.package_name, metadata.version, t.name, e
                    );
                }
            }
        }
        Ok(schedule_ids)
    }

    /// Load step 2: custom-poll triggers (the entries with
    /// `cron_expression.is_none()`).
    ///
    /// An in-process trigger (compiled into the host binary) reaches the
    /// runtime through `seed_from_inventory` after dlopen. A trigger in a
    /// different cdylib does NOT, and packaged workflows usually have such
    /// triggers. A separately compiled cdylib has its own
    /// `cloacina-workflow-plugin` linker symbols, so the `inventory::iter` of
    /// the host never sees its submissions. So, when the caller gives
    /// `library_data`, this step opens the cdylib with fidius. It registers an
    /// `FfiTriggerImpl` adapter for each custom-poll trigger that is not in the
    /// runtime. The adapter calls `poll()` through method index 6
    /// (`invoke_trigger_poll`) on the plugin of the cdylib.
    pub(super) fn step_load_custom_triggers(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        library_data: Option<&[u8]>,
    ) -> Result<Vec<String>, RegistryError> {
        // CLOACINA-T-1292: a trigger that a provider member runs loads in
        // `step_load_member_triggers`, not through the cdylib.
        let custom: Vec<&cloacina_workflow_plugin::TriggerPackageMetadata> = view
            .triggers
            .iter()
            .filter(|t| t.cron_expression.is_none() && t.member.is_none())
            .collect();
        if custom.is_empty() {
            return Ok(Vec::new());
        }
        let Some(runtime) = self.runtime.as_ref() else {
            warn!(
                "Package {} v{}: {} custom trigger(s) declared but no Runtime is attached",
                metadata.package_name,
                metadata.version,
                custom.len()
            );
            return Ok(Vec::new());
        };
        // FFI registration path: when the cdylib bytes are available,
        // build a shared fidius PluginHandle once and register an
        // FfiTriggerImpl per custom-poll trigger that isn't already in
        // the runtime. We share the handle across all triggers from
        // this package so we only pay the dlopen cost once.
        let ffi_plugin: Option<Arc<fidius_host::PluginHandle>> = if let Some(bytes) = library_data {
            let needs_ffi = custom
                .iter()
                .any(|t| runtime.get_trigger(&t.name).is_none());
            if needs_ffi {
                match load_plugin_handle_from_bytes(bytes) {
                    Ok(h) => Some(Arc::new(h)),
                    Err(e) => {
                        warn!(
                            "Package {} v{}: failed to open cdylib for FFI trigger \
                             registration ({}); custom triggers will fall back to \
                             inventory lookup only",
                            metadata.package_name, metadata.version, e
                        );
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        // CLOACINA-T-0924: the "already in the runtime, reuse it" fast path below
        // is what lets an inventory/self-registered trigger satisfy this
        // package. Ask first whether this package is *allowed* to claim the
        // name: an entry owned by a DIFFERENT package in the same tenant is a
        // loud load-time rejection, not a silent adoption (which would also let
        // this package's unload tear down the other package's trigger).
        let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
        let mut tracked = Vec::new();
        for t in &custom {
            let free = runtime.may_claim_trigger(&owner, &t.name).map_err(|e| {
                RegistryError::RegistrationFailed {
                    message: e.to_string(),
                }
            })?;
            if !free {
                tracked.push(t.name.clone());
                continue;
            }
            if let Some(handle) = ffi_plugin.as_ref() {
                let poll_interval = parse_humantime_duration(&t.poll_interval)
                    .unwrap_or_else(|| std::time::Duration::from_secs(60));
                let handle_for_ctor = handle.clone();
                let trigger_name = t.name.clone();
                let allow_concurrent = t.allow_concurrent;
                let cron_expression = t.cron_expression.clone();
                runtime
                    .try_register_trigger(&owner, t.name.clone(), move || {
                        std::sync::Arc::new(
                            crate::registry::loader::ffi_trigger::FfiTriggerImpl::new(
                                handle_for_ctor.clone(),
                                trigger_name.clone(),
                                poll_interval,
                                allow_concurrent,
                                cron_expression.clone(),
                            ),
                        ) as std::sync::Arc<dyn cloacina_workflow::Trigger>
                    })
                    .map_err(|e| RegistryError::RegistrationFailed {
                        message: e.to_string(),
                    })?;
                info!(
                    "Package {} v{}: registered FFI trigger adapter for '{}' (poll={:?})",
                    metadata.package_name, metadata.version, t.name, poll_interval
                );
                tracked.push(t.name.clone());
            } else {
                warn!(
                    "Package {} v{}: trigger '{}' declared in metadata but no Trigger impl in runtime",
                    metadata.package_name, metadata.version, t.name,
                );
            }
        }
        Ok(tracked)
    }

    /// Load step 2b (CLOACINA-T-1292): the triggers of the package that a
    /// provider member runs. Each trigger loads from the staged providers of
    /// the package on a blocking thread. It registers into the runtime under
    /// its declared name. A trigger that cannot load fails the package load.
    pub(super) async fn step_load_member_triggers(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        provider_root: Option<&std::path::Path>,
    ) -> Result<Vec<String>, RegistryError> {
        let members: Vec<cloacina_workflow_plugin::TriggerPackageMetadata> = view
            .triggers
            .iter()
            .filter(|t| t.member.is_some())
            .cloned()
            .collect();
        if members.is_empty() {
            return Ok(Vec::new());
        }

        #[cfg(not(feature = "constructors-wasm"))]
        {
            let _ = provider_root;
            return Err(RegistryError::RegistrationFailed {
                message: format!(
                    "package {} v{} declares {} trigger(s) from a provider member, but this \
                     host was built without the `constructors-wasm` feature",
                    metadata.package_name,
                    metadata.version,
                    members.len()
                ),
            });
        }

        #[cfg(feature = "constructors-wasm")]
        {
            let Some(root) = provider_root else {
                return Err(RegistryError::RegistrationFailed {
                    message: format!(
                        "package {} v{} declares {} trigger(s) from a provider member but has \
                         no bundled providers",
                        metadata.package_name,
                        metadata.version,
                        members.len()
                    ),
                });
            };
            let Some(runtime) = self.runtime.as_ref() else {
                warn!(
                    "Package {} v{}: {} member trigger(s) declared but no Runtime is attached",
                    metadata.package_name,
                    metadata.version,
                    members.len()
                );
                return Ok(Vec::new());
            };
            let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
            let mut tracked = Vec::new();
            for t in members {
                let free = runtime.may_claim_trigger(&owner, &t.name).map_err(|e| {
                    RegistryError::RegistrationFailed {
                        message: e.to_string(),
                    }
                })?;
                if !free {
                    tracked.push(t.name.clone());
                    continue;
                }
                let root = root.to_path_buf();
                let name = t.name.clone();
                let trigger = tokio::task::spawn_blocking(move || {
                    crate::registry::loader::load_packaged_member_trigger_in(&root, &t)
                })
                .await
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!("trigger '{name}': load join: {e}"),
                })?
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!(
                        "package {} v{}: trigger '{name}': {e}",
                        metadata.package_name, metadata.version
                    ),
                })?;
                runtime
                    .try_register_trigger(&owner, name.clone(), move || trigger.clone())
                    .map_err(|e| RegistryError::RegistrationFailed {
                        message: e.to_string(),
                    })?;
                info!(
                    "Package {} v{}: registered provider member trigger '{}'",
                    metadata.package_name, metadata.version, name
                );
                tracked.push(name);
            }
            Ok(tracked)
        }
    }

    /// Load step 3: reactors. Sends each reactor entry to the graph scheduler
    /// through `dispatch_package_reactors_into_scheduler`.
    pub(super) async fn step_load_reactors(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
        // CLOACINA-T-0925: where THIS package's bundled providers were staged. The
        // reactor's constructor ref and its provider-backed stream accumulators
        // resolve there — never against process-wide state another tenant shares.
        provider_root: Option<&std::path::Path>,
    ) -> Result<(), RegistryError> {
        self.step_load_reactors_from_library(metadata, view, manifest, provider_root, None)
            .await
    }

    /// [`Self::step_load_reactors`] for a Rust package with a loaded library
    /// (CLOACINA-T-1378). A polling accumulator of a reactor runs its poll
    /// function in `library`.
    pub(super) async fn step_load_reactors_from_library(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
        provider_root: Option<&std::path::Path>,
        library: Option<&Arc<crate::computation_graph::packaging_bridge::LoadedGraphPlugin>>,
    ) -> Result<(), RegistryError> {
        // CLOACINA-T-1135: the reactor of this package that its graph binds
        // to runs with the graph's input strategy (the manifest's, else the
        // graph's own), on every load path. A reactor of another package keeps
        // its own; a graph that differs from it fails its load.
        let graph_reactor = view.graph.as_ref().and_then(|graph| {
            let name = graph.trigger_reactor.as_deref()?;
            let strategy = manifest
                .input_strategy
                .as_deref()
                .unwrap_or(&graph.input_strategy);
            Some((
                name,
                crate::computation_graph::packaging_bridge::input_strategy_named(strategy),
            ))
        });
        self.step_load_reactors_with(
            metadata,
            view,
            manifest,
            provider_root,
            graph_reactor,
            library,
        )
        .await
    }

    /// [`Self::step_load_reactors`], with two values from the caller: the
    /// reactor that the graph of the package binds to, and the input strategy
    /// of the graph. The in-process Python load takes them from the graph
    /// declaration of its import (CLOACINA-T-1135).
    pub(super) async fn step_load_reactors_with(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
        provider_root: Option<&std::path::Path>,
        graph_reactor: Option<(&str, crate::computation_graph::reactor::InputStrategy)>,
        library: Option<&Arc<crate::computation_graph::packaging_bridge::LoadedGraphPlugin>>,
    ) -> Result<(), RegistryError> {
        if view.reactors.is_empty() {
            return Ok(());
        }
        let dispatched = {
            let scheduler_guard = self.graph_scheduler.read().await;
            let Some(scheduler) = scheduler_guard.as_ref() else {
                warn!(
                    "Package {} v{}: {} reactor(s) declared but no ComputationGraphScheduler is configured",
                    metadata.package_name,
                    metadata.version,
                    view.reactors.len()
                );
                return Ok(());
            };
            crate::computation_graph::packaging_bridge::dispatch_package_reactors_from_library(
                &view.reactors,
                scheduler,
                &manifest.accumulators,
                Some(self.config.default_tenant_id.clone()),
                provider_root,
                graph_reactor,
                library,
            )
            .await
        };
        // CLOACINA-T-1153: a reactor that cannot load fails the package load.
        if let Err(e) = dispatched {
            return Err(self
                .refuse_graph_load(
                    metadata,
                    &reactor_names_of(view),
                    &format!("its reactors cannot be loaded: {e}"),
                )
                .await);
        }
        Ok(())
    }

    /// Load step 4: trigger-less graphs.
    ///
    /// An in-process trigger-less graph (compiled into the host binary)
    /// reaches the runtime through `seed_from_inventory` after dlopen.
    /// A trigger-less graph in a different cdylib does NOT, for the same
    /// linker-section reason as triggers (CLOACINA-T-0553). When the caller gives
    /// `library_data`, this step calls `get_triggerless_graph_metadata` (FFI
    /// method index 7). For each entry that is not in the runtime, it
    /// registers a `TriggerlessGraphRegistration`. Its `graph_fn` calls
    /// `invoke_triggerless_graph` (FFI method index 8). The step returns each
    /// registered name, so the unload can remove them.
    pub(super) async fn step_load_triggerless_cgs(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        library_data: Option<&[u8]>,
    ) -> Result<Vec<String>, RegistryError> {
        let Some(bytes) = library_data else {
            return Ok(Vec::new());
        };
        let Some(runtime) = self.runtime.as_ref() else {
            return Ok(Vec::new());
        };

        // CLOACINA-T-1153: an error of the read or of the open of the library
        // fails the package load. A library that does not implement the call
        // has no trigger-less graph.
        let triggerless_meta = match self
            .package_loader
            .extract_triggerless_graph_metadata(bytes)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                return Err(self
                    .refuse_graph_load(
                        metadata,
                        &reactor_names_of(view),
                        &format!("its trigger-less computation graphs cannot be read: {e}"),
                    )
                    .await);
            }
        };
        if triggerless_meta.is_empty() {
            return Ok(Vec::new());
        }

        let needs_handle = triggerless_meta
            .iter()
            .any(|m| runtime.get_triggerless_graph(&m.name).is_none());
        let plugin_handle: Option<Arc<fidius_host::PluginHandle>> = if needs_handle {
            match load_plugin_handle_from_bytes(bytes) {
                Ok(h) => Some(Arc::new(h)),
                Err(e) => {
                    return Err(self
                        .refuse_graph_load(
                            metadata,
                            &reactor_names_of(view),
                            &format!(
                                "the library of its trigger-less computation graphs cannot be \
                                 opened: {e}"
                            ),
                        )
                        .await);
                }
            }
        } else {
            None
        };

        // CLOACINA-T-0924: same claim check as custom triggers — reuse an entry
        // this package may own, reject one a different package holds.
        let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
        let mut registered = Vec::new();
        let mut newly_registered: Vec<String> = Vec::new();
        for entry in triggerless_meta {
            let free = match runtime.may_claim_triggerless_graph(&owner, &entry.name) {
                Ok(free) => free,
                Err(e) => {
                    for name in &newly_registered {
                        runtime.unregister_triggerless_graph(name);
                    }
                    return Err(self
                        .refuse_graph_load(
                            metadata,
                            &reactor_names_of(view),
                            &format!(
                                "its trigger-less computation graph '{}' cannot be \
                                 registered: {e}",
                                entry.name
                            ),
                        )
                        .await);
                }
            };
            if !free {
                registered.push(entry.name.clone());
                continue;
            }
            let Some(handle) = plugin_handle.as_ref() else {
                // The library was not opened because every graph of this name
                // is already in the runtime (linked into the host): the name
                // resolves there.
                warn!(
                    "Package {} v{}: trigger-less graph '{}' declared in metadata but \
                     no PluginHandle available for FFI dispatch",
                    metadata.package_name, metadata.version, entry.name,
                );
                continue;
            };
            let graph_fn =
                crate::registry::loader::ffi_triggerless_graph::build_ffi_triggerless_graph_fn(
                    handle.clone(),
                    entry.name.clone(),
                    entry.terminal_node_names.len(),
                );
            let name_for_ctor = entry.name.clone();
            let terminal_names = entry.terminal_node_names.clone();
            if let Err(e) =
                runtime.try_register_triggerless_graph(&owner, entry.name.clone(), move || {
                    cloacina_workflow_plugin::TriggerlessGraphRegistration {
                        name: name_for_ctor.clone(),
                        graph_fn: graph_fn.clone(),
                        terminal_node_names: terminal_names.clone(),
                    }
                })
            {
                for name in &newly_registered {
                    runtime.unregister_triggerless_graph(name);
                }
                return Err(self
                    .refuse_graph_load(
                        metadata,
                        &reactor_names_of(view),
                        &format!(
                            "its trigger-less computation graph '{}' cannot be registered: {e}",
                            entry.name
                        ),
                    )
                    .await);
            }
            info!(
                "Package {} v{}: registered FFI trigger-less graph '{}' (terminals={:?})",
                metadata.package_name, metadata.version, entry.name, entry.terminal_node_names,
            );
            newly_registered.push(entry.name.clone());
            registered.push(entry.name);
        }
        Ok(registered)
    }

    /// Load step 5: reactor-bound graphs. Sends the one computation graph of
    /// `view.graph` to the scheduler. It merges the accumulator config
    /// overrides of the manifest into the graph.
    pub(super) async fn step_load_reactor_bound_cgs(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
        // Builds the graph's declaration from its metadata, with the
        // manifest applied: a package load opens the package's library for
        // the graph function.
        build: impl FnOnce(
            &cloacina_workflow_plugin::GraphPackageMetadata,
        ) -> Result<
            crate::computation_graph::scheduler::ComputationGraphDeclaration,
            String,
        >,
        // CLOACINA-T-0925: this package's staged provider tree (see
        // `step_load_reactors`).
        provider_root: Option<&std::path::Path>,
    ) -> Result<Option<String>, RegistryError> {
        let Some(graph_meta) = view.graph.clone() else {
            return Ok(None);
        };
        info!(
            "Computation graph detected: {} (accumulators: {:?})",
            graph_meta.graph_name,
            graph_meta
                .accumulators
                .iter()
                .map(|a| &a.name)
                .collect::<Vec<_>>()
        );
        // Merge manifest accumulator configs into FFI defaults.
        let mut graph_meta = graph_meta;
        for manifest_acc in &manifest.accumulators {
            if let Some(ffi_acc) = graph_meta
                .accumulators
                .iter_mut()
                .find(|a| a.name == manifest_acc.name)
            {
                ffi_acc.accumulator_type = manifest_acc.accumulator_type.clone();
                ffi_acc.config = manifest_acc.config.clone();
            }
        }
        // CLOACINA-T-0918: honor the manifest's `[metadata] input_strategy`.
        // The `package!()` FFI shell can't see package.toml at metadata
        // time (and the Rust authoring surface has no per-graph strategy),
        // so it always reports the wire default ("latest"). The manifest is
        // authoritative here — without this override a declared
        // `input_strategy = "sequential"` was silently ignored.
        if let Some(strategy) = &manifest.input_strategy {
            graph_meta.input_strategy = strategy.clone();
        }
        // CLOACINA-T-1235: an unknown accumulator type refuses the package,
        // in place of a passthrough accumulator.
        for acc in &graph_meta.accumulators {
            if let Err(reason) = crate::computation_graph::packaging_bridge::check_accumulator_type(
                &acc.name,
                &acc.accumulator_type,
            ) {
                return Err(self
                    .refuse_graph_load(
                        metadata,
                        &reactor_names_of(view),
                        &format!("computation graph '{}': {reason}", graph_meta.graph_name),
                    )
                    .await);
            }
        }

        let scheduler_guard = self.graph_scheduler.read().await;
        let Some(scheduler) = scheduler_guard.as_ref() else {
            warn!(
                "Computation graph '{}' detected but no ComputationGraphScheduler configured",
                graph_meta.graph_name
            );
            return Ok(Some(graph_meta.graph_name));
        };

        // CLOACINA-T-0554 Phase 2: cross-package contract validation. When the
        // subscriber binds to a reactor it does not own (publisher loaded
        // by a previous package), validate the subscriber's declared
        // accumulator names match the upstream reactor's contract before
        // we hand the declaration to the scheduler. The error path here
        // names the offending package + the missing accumulators, which
        // is more actionable than the generic "different contract"
        // message that surfaces from `load_reactor`'s idempotent guard.
        if let Some(upstream_reactor_name) = graph_meta.trigger_reactor.as_deref() {
            let publisher_in_same_package = view
                .reactors
                .iter()
                .any(|r| r.name == upstream_reactor_name);
            if !publisher_in_same_package {
                if let Some(upstream_acc_names) = scheduler
                    .reactor_accumulator_names(upstream_reactor_name, self.tenant_scope())
                    .await
                {
                    let upstream_set: std::collections::HashSet<&str> =
                        upstream_acc_names.iter().map(|s| s.as_str()).collect();
                    let missing: Vec<String> = graph_meta
                        .accumulators
                        .iter()
                        .filter(|a| !upstream_set.contains(a.name.as_str()))
                        .map(|a| a.name.clone())
                        .collect();
                    if !missing.is_empty() {
                        // CLOACINA-T-1262: a later pass cannot clear this, so
                        // the version is refused, not tried again.
                        drop(scheduler_guard);
                        return Err(self
                            .refuse_graph_load(
                                metadata,
                                &reactor_names_of(view),
                                &outside_contract_reason(
                                    &graph_meta.graph_name,
                                    upstream_reactor_name,
                                    &missing,
                                    &upstream_acc_names,
                                ),
                            )
                            .await);
                    }
                } else {
                    // A publisher not loaded yet can load on a later pass:
                    // the load fails and is tried again (CLOACINA-T-1262).
                    return Err(RegistryError::RegistrationFailed {
                        message: format!(
                            "package '{}' subscribes to reactor '{}' but no such reactor is loaded; \
                             the publishing package must load before its subscribers",
                            metadata.package_name, upstream_reactor_name,
                        ),
                    });
                }
            }
        }

        // CLOACINA-T-1153: a graph library that cannot be opened fails the
        // load, in place of a graph that fails each firing.
        let mut decl = match build(&graph_meta) {
            Ok(decl) => decl,
            Err(reason) => {
                drop(scheduler_guard);
                return Err(self
                    .refuse_graph_load(metadata, &reactor_names_of(view), &reason)
                    .await);
            }
        };
        decl.tenant_id = Some(self.config.default_tenant_id.clone());

        // Mirror the CG into the scoped Runtime so executors can look it
        // up without going through the global registry.
        if let Some(runtime) = &self.runtime {
            let graph_fn = decl.reactor.graph_fn.clone();
            let accumulator_names: Vec<String> =
                decl.accumulators.iter().map(|a| a.name.clone()).collect();
            let reaction_mode = graph_meta.reaction_mode.clone();
            // CLOACINA-T-0924: attributed so a second package claiming this graph
            // name inside the same tenant is rejected loudly.
            let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
            runtime
                .try_register_computation_graph(&owner, graph_meta.graph_name.clone(), move || {
                    crate::ComputationGraphRegistration {
                        graph_fn: graph_fn.clone(),
                        trigger_reactor: None,
                        accumulator_names: accumulator_names.clone(),
                        reaction_mode: reaction_mode.clone(),
                    }
                })
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: e.to_string(),
                })?;
        }

        if let Err(e) = scheduler.load_graph_in(decl, provider_root).await {
            // CLOACINA-T-1135, CLOACINA-T-1153: a graph that does not load
            // fails the package load, and is not left in the runtime.
            drop(scheduler_guard);
            if let Some(runtime) = &self.runtime {
                runtime.unregister_computation_graph(&graph_meta.graph_name);
            }
            return Err(self
                .refuse_graph_load(
                    metadata,
                    &reactor_names_of(view),
                    &graph_load_reason(&graph_meta.graph_name, &e),
                )
                .await);
        }
        info!(
            "Computation graph '{}' loaded into ComputationGraphScheduler",
            graph_meta.graph_name
        );

        Ok(Some(graph_meta.graph_name))
    }

    /// Stages the constructor providers in a package (CLOACINA-T-0836/T-0831).
    /// It gets the `package_providers` rows and unpacks each archive into a new
    /// `providers/` tree. Returns the staged root, or `None` when the package
    /// holds no providers.
    ///
    /// BOTH load paths use it. The Rust branch calls it in Step 0/5b, before it
    /// resolves the FFI constructor declarations. The Python branch calls it
    /// BEFORE the module import, so `cloaca.constructor(...)` calls resolve
    /// against the staged providers during the load.
    ///
    /// CLOACINA-T-0925: the staging does NOT point a process-global search path at
    /// the result. The tenant is the isolation boundary, and the reconciler of
    /// each tenant runs its own loop in this process at the same time. A shared
    /// directory let one tenant see the staged providers of a different tenant,
    /// and overwrite them in a race.
    ///
    /// Now the caller owns the root. It gives the root to each host-side
    /// resolution site as an argument. Around the module import, it installs the
    /// root as a [`crate::registry::loader::ScopedProviderSearch`]. That is for
    /// the call sites (Python's `cloaca.constructor`) that cannot take it as an argument.
    ///
    /// The unpacked directory must stay while the process uses the search path,
    /// because each node load reads the wasm components again. So the function
    /// keeps the directory on purpose: one small directory for each loaded
    /// package version. Nothing in the process removes it.
    ///
    /// The function fails closed. A host built without `constructors-wasm`
    /// cannot resolve the providers of a package. For such a package, the
    /// function returns an error, and not a failure later at import or execute.
    pub(super) async fn stage_bundled_providers(
        &self,
        metadata: &WorkflowMetadata,
    ) -> Result<Option<std::path::PathBuf>, RegistryError> {
        let providers = self
            .registry
            .get_package_providers(&metadata.package_name, &metadata.version)
            .await?;
        if providers.is_empty() {
            // Hermeticity: a package that bundles NOTHING must not resolve its
            // constructor refs against whatever bundle another load staged. The
            // `None` root becomes a `ProviderScope::Unbundled` at the call site,
            // which skips the process-wide override for THIS load only (the
            // pre-T-0925 code cleared that override process-wide, which fixed the
            // load-order dependence but stomped every other tenant in flight).
            // Already-loaded nodes are unaffected — they hold their wasm handles.
            return Ok(None);
        }

        #[cfg(not(feature = "constructors-wasm"))]
        {
            Err(RegistryError::RegistrationFailed {
                message: format!(
                    "package {} v{} bundles {} constructor provider(s), but this host was \
                     built without the `constructors-wasm` feature — it cannot resolve WASM \
                     constructor providers (fail closed)",
                    metadata.package_name,
                    metadata.version,
                    providers.len()
                ),
            })
        }

        #[cfg(feature = "constructors-wasm")]
        {
            use crate::registry::loader::unpack_provider_archive;

            let providers_root = tempfile::TempDir::new()
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!("create providers dir: {e}"),
                })?
                .keep();
            for (provider_name, archive_bytes) in &providers {
                let archive_path = providers_root.join(format!("{provider_name}.cloacina"));
                std::fs::write(&archive_path, archive_bytes).map_err(|e| {
                    RegistryError::RegistrationFailed {
                        message: format!("stage provider archive '{provider_name}': {e}"),
                    }
                })?;
                unpack_provider_archive(&archive_path, &providers_root, &[]).map_err(|e| {
                    RegistryError::RegistrationFailed {
                        message: format!("unpack bundled provider '{provider_name}': {e}"),
                    }
                })?;
            }
            info!(
                "Unpacked {} bundled provider(s) for {} v{} into {}",
                providers.len(),
                metadata.package_name,
                metadata.version,
                providers_root.display()
            );
            Ok(Some(providers_root))
        }
    }

    /// Load step 5b (CLOACINA-T-0832/T-0836): resolves the packaged `constructor!`
    /// nodes against the providers in the package. It registers each node as a
    /// task in the runtime registry. So step 6 puts them in the DAG as it puts
    /// each other task.
    ///
    /// The flow:
    /// 1. It reads the `ConstructorPackageMetadata` declarations of the cdylib
    ///    (FFI method 10). A package with no constructor costs one FFI call.
    /// 2. If declarations exist, it uses the providers that
    ///    [`Self::stage_bundled_providers`] staged. When the caller gives no
    ///    root, it stages them itself.
    /// 3. It resolves each declaration with `load_constructor_node_in`, with the
    ///    member select in the configure payload and the capability grants of the tenant.
    /// 4. It registers the node under `TaskNamespace(tenant, package, workflow, id)`.
    ///
    /// It fails closed: a package that declares constructor nodes and holds no
    /// providers does not load. A member, a grant or a config that does not
    /// resolve also stops the load.
    ///
    /// `provider_root` is the tree where [`Self::stage_bundled_providers`]
    /// staged the providers of this package (`None` = it holds none). Each node
    /// resolves against THAT directory explicitly (CLOACINA-T-0925). The resolution
    /// runs on a `spawn_blocking` thread. A read of a process-global there
    /// would race with the loads of the other tenants.
    ///
    /// A known limit of v1 (CLOACINA-T-0836): the unload of the package does not
    /// remove the constructor nodes. They go away with the runtime.
    pub(super) async fn step_load_constructor_nodes(
        &self,
        metadata: &WorkflowMetadata,
        library_data: &[u8],
        provider_root: Option<std::path::PathBuf>,
    ) -> Result<(), RegistryError> {
        let declarations = self
            .package_loader
            .extract_constructor_metadata(library_data)
            .await
            .map_err(RegistryError::Loader)?;
        if declarations.is_empty() {
            return Ok(());
        }

        #[cfg(not(feature = "constructors-wasm"))]
        {
            let _ = provider_root;
            return Err(RegistryError::RegistrationFailed {
                message: format!(
                    "package {} v{} declares {} constructor node(s), but this host was built \
                     without the `constructors-wasm` feature — it cannot resolve WASM \
                     constructor providers (fail closed)",
                    metadata.package_name,
                    metadata.version,
                    declarations.len()
                ),
            });
        }

        #[cfg(feature = "constructors-wasm")]
        {
            use crate::registry::loader::grants::GrantSpec;
            use crate::registry::loader::load_constructor_node_in;

            // Fail closed: decls with no bundle refuse to load — the hermetic
            // guarantee. Step 0 already staged; re-stage only if the caller had
            // nothing to hand us (keeps the direct-call test seam working).
            let providers_root = match provider_root {
                Some(root) => Some(root),
                None => self.stage_bundled_providers(metadata).await?,
            };
            let Some(providers_root) = providers_root else {
                return Err(RegistryError::RegistrationFailed {
                    message: format!(
                        "package {} v{} declares {} constructor node(s) but has NO bundled \
                         providers — the build step must bundle each `from` provider \
                         (CLOACI-T-0836) before the reconciler can resolve them",
                        metadata.package_name,
                        metadata.version,
                        declarations.len()
                    ),
                });
            };

            let runtime =
                self.runtime
                    .as_ref()
                    .ok_or_else(|| RegistryError::RegistrationFailed {
                        message: format!(
                            "package {} declares constructor nodes but the reconciler has no \
                         Runtime attached",
                            metadata.package_name
                        ),
                    })?;
            let tenant = self.config.default_tenant_id.as_str();

            // Resolve + register each declared node. wasmtime compilation is
            // blocking work; hop off the async executor per node.
            for decl in declarations {
                let namespace =
                    TaskNamespace::new(tenant, &metadata.package_name, &decl.workflow, &decl.id);
                let dependencies: Vec<TaskNamespace> = decl
                    .dependencies
                    .iter()
                    .map(|dep| {
                        TaskNamespace::new(tenant, &metadata.package_name, &decl.workflow, dep)
                    })
                    .collect();
                let grants = GrantSpec::from_pairs(decl.grants.clone());

                let (node_id, from, constructor) =
                    (decl.id.clone(), decl.from.clone(), decl.constructor.clone());
                // Config values crossed the FFI wire JSON-encoded (bincode can't
                // carry `serde_json::Value`); parse each back before binding.
                let config: Vec<(String, serde_json::Value)> = decl
                    .config
                    .iter()
                    .map(|(k, raw)| {
                        serde_json::from_str(raw)
                            .map(|v| (k.clone(), v))
                            .map_err(|e| RegistryError::RegistrationFailed {
                                message: format!(
                                    "constructor node '{}': config value for '{}' is not \
                                     valid JSON ({raw}): {e}",
                                    decl.id, k
                                ),
                            })
                    })
                    .collect::<Result<_, _>>()?;
                let search_path = providers_root.clone();
                let node = tokio::task::spawn_blocking(move || {
                    load_constructor_node_in(
                        &search_path,
                        &node_id,
                        &from,
                        &constructor,
                        config,
                        dependencies,
                        grants,
                    )
                })
                .await
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!("constructor node '{}' load join: {e}", decl.id),
                })?
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!(
                        "resolve constructor node '{}' (from = '{}', constructor = '{}') for \
                         package {} v{}: {e}",
                        decl.id,
                        decl.from,
                        decl.constructor,
                        metadata.package_name,
                        metadata.version
                    ),
                })?;

                runtime.register_task(namespace.clone(), move || node.clone());
                info!(
                    "Registered packaged constructor node {} (from = '{}', constructor = '{}')",
                    namespace, decl.from, decl.constructor
                );
            }

            Ok(())
        }
    }

    /// Checks where the tasks of a package want to run (CLOACINA-T-1027).
    ///
    /// It asks the registered [`TaskPlacementCheck`](crate::registry::TaskPlacementCheck)
    /// about the tasks of the package, as the runtime holds them after the task
    /// registration. The check refuses a package with a task that names an
    /// agent pool that the tenant does not have. It also refuses a task that
    /// requests more than one agent of its pool can hold. Then the load fails,
    /// and the package row gets build status `failed` with the reason. The
    /// publisher sees the reason where a failed build shows, and the reconciler
    /// does not offer the package for a load again.
    ///
    /// This function does not check a package whose tasks name no pool and
    /// request nothing. So a package from before placements loads with no check.
    pub(super) async fn check_task_placement(
        &self,
        metadata: &WorkflowMetadata,
        task_namespaces: &[TaskNamespace],
    ) -> Result<(), RegistryError> {
        let (Some(check), Some(runtime)) = (&self.placement_check, &self.runtime) else {
            return Ok(());
        };
        let tasks: Vec<crate::registry::PlacedTask> = task_namespaces
            .iter()
            .filter_map(|ns| {
                runtime
                    .get_task(ns)
                    .map(|task| crate::registry::PlacedTask {
                        task_id: ns.task_id.clone(),
                        placement: task.placement(),
                    })
            })
            .filter(|t| {
                t.placement.pool.is_some()
                    || t.placement.cpu.is_some()
                    || t.placement.memory.is_some()
            })
            .collect();
        if tasks.is_empty() {
            return Ok(());
        }
        let Err(reason) = check.check(&self.config.default_tenant_id, &tasks).await else {
            return Ok(());
        };
        let message = format!(
            "package {} v{} is refused: {}",
            metadata.package_name, metadata.version, reason
        );
        warn!("{}", message);
        match self.registry.refuse_package(metadata.id, &message).await {
            Ok(true) => {}
            Ok(false) => debug!(
                "refused package {} v{}: this registry records no build status",
                metadata.package_name, metadata.version
            ),
            Err(e) => warn!(
                "could not record the refusal of package {} v{}: {}",
                metadata.package_name, metadata.version, e
            ),
        }
        Err(RegistryError::ValidationError { reason: message })
    }

    /// Refuses a package whose computation graph does not load
    /// (CLOACINA-T-1153). The load fails, and the version row gets build
    /// status `failed` with the reason. The versions list shows it, as for a
    /// failed build. The version stays out of service.
    ///
    /// The function unloads each of `reactors` that the scheduler runs and that
    /// no loaded package of this reconciler holds. The refused load put it
    /// there, and it would run with no graph.
    pub(super) async fn refuse_graph_load(
        &self,
        metadata: &WorkflowMetadata,
        reactors: &[String],
        reason: &str,
    ) -> RegistryError {
        self.unload_reactors_of_refused_load(metadata, reactors)
            .await;
        let message = format!(
            "package {} v{} is refused: {}",
            metadata.package_name, metadata.version, reason
        );
        warn!("{}", message);
        match self.registry.refuse_package(metadata.id, &message).await {
            Ok(true) => {}
            Ok(false) => debug!(
                "refused package {} v{}: this registry records no build status",
                metadata.package_name, metadata.version
            ),
            Err(e) => warn!(
                "could not record the refusal of package {} v{}: {}",
                metadata.package_name, metadata.version, e
            ),
        }
        RegistryError::ValidationError { reason: message }
    }

    /// Unloads each of `reactors` that no loaded package holds (see
    /// [`Self::refuse_graph_load`]).
    async fn unload_reactors_of_refused_load(
        &self,
        metadata: &WorkflowMetadata,
        reactors: &[String],
    ) {
        if reactors.is_empty() {
            return;
        }
        let held: std::collections::HashSet<String> = self
            .loaded_packages
            .read()
            .await
            .values()
            .flat_map(|state| state.reactor_names.iter().cloned())
            .collect();
        let scheduler_guard = self.graph_scheduler.read().await;
        let Some(scheduler) = scheduler_guard.as_ref() else {
            return;
        };
        for name in reactors.iter().filter(|name| !held.contains(*name)) {
            match scheduler.unload_reactor(name, self.tenant_scope()).await {
                Ok(()) => {
                    if let Some(runtime) = &self.runtime {
                        runtime.unregister_reactor(name);
                    }
                }
                Err(e) if e.contains("not loaded") => {}
                Err(e) => warn!(
                    "Package {} v{} is refused; its reactor '{}' could not be unloaded: {}",
                    metadata.package_name, metadata.version, name, e
                ),
            }
        }
    }

    /// Refuses a package version that this host cannot run (CLOACINA-T-1229).
    /// The reconciler keeps the version in a set. So the next passes do not try
    /// it again, and the reconciler logs the refusal once.
    pub(super) async fn refuse_for_host(
        &self,
        metadata: &WorkflowMetadata,
        what: &str,
        reason: &str,
    ) -> RegistryError {
        self.host_refused.write().await.insert(metadata.id);
        RegistryError::ValidationError {
            reason: format!(
                "package {} v{} is refused: it {what}, and {reason}",
                metadata.package_name, metadata.version
            ),
        }
    }

    /// Load step 6: workflows. Registers the tasks and the workflow, and
    /// validates the `#[workflow(triggers = [...])]` subscriptions against the runtime.
    ///
    /// Returns the task namespaces, the workflow name and the reactors that the
    /// workflow subscribes to (CLOACINA-T-1224).
    pub(super) async fn step_load_workflows(
        &self,
        metadata: &WorkflowMetadata,
        library_data: &[u8],
    ) -> Result<
        (
            Vec<TaskNamespace>,
            Option<String>,
            Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>,
        ),
        RegistryError,
    > {
        let task_namespaces = self.register_package_tasks(metadata, library_data).await?;
        // CLOACINA-T-1027: for a Rust package this is the first moment its
        // tasks are known (after the compile). A refused package leaves no
        // task behind.
        if let Err(refused) = self.check_task_placement(metadata, &task_namespaces).await {
            if let Some(runtime) = &self.runtime {
                for ns in &task_namespaces {
                    runtime.unregister_task(ns);
                }
            }
            if let Err(e) = self
                .task_registrar
                .unregister_package_tasks(&metadata.id.to_string())
            {
                warn!("could not unregister the tasks of a refused package: {}", e);
            }
            return Err(refused);
        }
        let workflow_name = self
            .register_package_workflows(metadata, library_data)
            .await?;
        // CLOACINA-T-0554 Phase 2 e2e fix: seed inventory BEFORE the trigger
        // subscription validator runs. `register_package_tasks` above
        // dlopened the cdylib, which triggered the package's
        // `inventory::submit!` blocks. Without this seed call, the
        // submitted entries sit in inventory but aren't reflected in
        // the runtime's trigger registry yet, so a workflow that
        // declares `triggers = [...]` against a trigger from the same
        // cdylib would always fail validation. The end-of-load seed
        // call elsewhere covers re-seeds for late lookups; this one
        // makes the in-package case work.
        if let Some(runtime) = &self.runtime {
            runtime.seed_from_inventory();
        }
        let reactor_subscriptions = self
            .validate_workflow_trigger_subscriptions(metadata, library_data)
            .await?;
        Ok((task_namespaces, workflow_name, reactor_subscriptions))
    }
}

/// CLOACINA-T-0554: one package metadata view, the input of the ordered load steps.
/// It holds wire-format types from `cloacina-workflow-plugin`. The Rust FFI
/// path (`build_view_rust`) and the Python Runtime path (`build_view_python`)
/// both make values of this shape.
pub(super) struct PackageLoadView {
    pub(super) triggers: Vec<cloacina_workflow_plugin::TriggerPackageMetadata>,
    pub(super) reactors: Vec<cloacina_workflow_plugin::ReactorPackageMetadata>,
    pub(super) graph: Option<cloacina_workflow_plugin::GraphPackageMetadata>,
}

/// Returns the computation graph parts that a package declares, in words for
/// a refusal (CLOACINA-T-1229): its graph, or else its reactors. Returns `None`
/// when it declares neither.
fn declared_graph_parts(view: &PackageLoadView) -> Option<String> {
    if let Some(graph) = &view.graph {
        return Some(format!(
            "declares the computation graph '{}'",
            graph.graph_name
        ));
    }
    let names: Vec<&str> = view.reactors.iter().map(|r| r.name.as_str()).collect();
    match names.as_slice() {
        [] => None,
        [one] => Some(format!("declares the reactor '{one}'")),
        many => Some(format!("declares the reactors '{}'", many.join("', '"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Runtime;
    use crate::registry::reconciler::ReconcilerConfig;
    use crate::registry::workflow_registry::filesystem::FilesystemWorkflowRegistry;
    use serial_test::serial;
    use std::sync::Arc;
    use uuid::Uuid;

    /// Makes a minimal RegistryReconciler for tests, with a scoped empty
    /// Runtime. So the trigger tracking does not depend on process globals.
    fn make_test_reconciler() -> RegistryReconciler {
        let registry = Arc::new(FilesystemWorkflowRegistry::new(vec![]));
        let config = ReconcilerConfig::default();
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let reconciler = RegistryReconciler::new(registry, config, rx)
            .expect("Failed to create test reconciler");
        reconciler.with_runtime(Arc::new(Runtime::empty()))
    }

    fn runtime_of(r: &RegistryReconciler) -> Arc<Runtime> {
        r.runtime.clone().expect("reconciler must have a runtime")
    }

    // ── CLOACINA-T-1027: the check of task placements at load ────────────────

    mod placement_check {
        use super::*;
        use crate::registry::traits::WorkflowRegistry;
        use crate::registry::types::LoadedWorkflow;
        use crate::registry::{PlacedTask, TaskPlacementCheck};
        use async_trait::async_trait;
        use cloacina_workflow::TaskPlacement;
        use std::sync::Mutex;

        /// A registry that records each refusal.
        #[derive(Default)]
        pub(super) struct RefusalRecorder {
            pub(super) refused: Mutex<Vec<(WorkflowPackageId, String)>>,
        }

        #[async_trait]
        impl WorkflowRegistry for RefusalRecorder {
            async fn register_workflow(
                &mut self,
                _package_data: Vec<u8>,
            ) -> Result<WorkflowPackageId, RegistryError> {
                unimplemented!("stub")
            }
            async fn get_workflow(
                &self,
                _package_name: &str,
                _version: &str,
            ) -> Result<Option<LoadedWorkflow>, RegistryError> {
                Ok(None)
            }
            async fn list_workflows(&self) -> Result<Vec<WorkflowMetadata>, RegistryError> {
                Ok(vec![])
            }
            async fn unregister_workflow(
                &mut self,
                _package_name: &str,
                _version: &str,
            ) -> Result<(), RegistryError> {
                Ok(())
            }
            async fn refuse_package(
                &self,
                package_id: WorkflowPackageId,
                reason: &str,
            ) -> Result<bool, RegistryError> {
                self.refused
                    .lock()
                    .unwrap()
                    .push((package_id, reason.to_string()));
                Ok(true)
            }
        }

        /// A check that knows the pools `default` and `large`, and records
        /// each request.
        #[derive(Default)]
        struct KnownPools {
            asked: Mutex<Vec<(String, Vec<PlacedTask>)>>,
        }

        #[async_trait]
        impl TaskPlacementCheck for KnownPools {
            async fn check(&self, tenant_id: &str, tasks: &[PlacedTask]) -> Result<(), String> {
                self.asked
                    .lock()
                    .unwrap()
                    .push((tenant_id.to_string(), tasks.to_vec()));
                for task in tasks {
                    let pool = task.placement.pool_name();
                    if pool != "default" && pool != "large" {
                        return Err(format!(
                            "task '{}' names the agent pool '{}', which the tenant '{}' does \
                             not have",
                            task.task_id, pool, tenant_id
                        ));
                    }
                }
                Ok(())
            }
        }

        /// A task that declares a placement and does nothing.
        struct PlacedStub {
            id: String,
            placement: TaskPlacement,
        }

        #[async_trait]
        impl crate::Task for PlacedStub {
            async fn execute(
                &self,
                context: crate::Context<serde_json::Value>,
            ) -> Result<crate::Context<serde_json::Value>, crate::TaskError> {
                Ok(context)
            }
            fn id(&self) -> &str {
                &self.id
            }
            fn dependencies(&self) -> &[TaskNamespace] {
                &[]
            }
            fn placement(&self) -> TaskPlacement {
                self.placement.clone()
            }
        }

        fn reconciler(
            registry: Arc<RefusalRecorder>,
            check: Option<Arc<KnownPools>>,
        ) -> RegistryReconciler {
            let config = ReconcilerConfig {
                default_tenant_id: "acme".to_string(),
                ..ReconcilerConfig::default()
            };
            let (_tx, rx) = tokio::sync::watch::channel(false);
            let mut reconciler = RegistryReconciler::new(registry, config, rx)
                .expect("create reconciler")
                .with_runtime(Arc::new(Runtime::empty()));
            // Never the process-wide registration: each test says what it has.
            reconciler.placement_check = None;
            match check {
                Some(check) => reconciler.with_placement_check(check),
                None => reconciler,
            }
        }

        /// Registers tasks in the runtime of the reconciler, as a package load does.
        fn register(
            reconciler: &RegistryReconciler,
            tasks: &[(&str, TaskPlacement)],
        ) -> Vec<TaskNamespace> {
            let runtime = runtime_of(reconciler);
            tasks
                .iter()
                .map(|(id, placement)| {
                    let ns = TaskNamespace::new("acme", "test-pkg", "test-workflow", id);
                    let (id, placement) = (id.to_string(), placement.clone());
                    runtime.register_task(ns.clone(), move || {
                        Arc::new(PlacedStub {
                            id: id.clone(),
                            placement: placement.clone(),
                        }) as Arc<dyn crate::Task>
                    });
                    ns
                })
                .collect()
        }

        fn in_pool(pool: &str, memory: &str) -> TaskPlacement {
            TaskPlacement {
                pool: Some(pool.to_string()),
                memory: Some(memory.to_string()),
                ..Default::default()
            }
        }

        #[tokio::test]
        async fn a_task_of_an_unknown_pool_refuses_the_package_and_records_the_reason() {
            let registry = Arc::new(RefusalRecorder::default());
            let check = Arc::new(KnownPools::default());
            let reconciler = reconciler(registry.clone(), Some(check.clone()));
            let metadata = make_test_metadata();
            let namespaces = register(
                &reconciler,
                &[
                    ("plain", TaskPlacement::default()),
                    ("train_model", in_pool("gpu", "8Gi")),
                ],
            );

            let err = reconciler
                .check_task_placement(&metadata, &namespaces)
                .await
                .expect_err("the package is refused");
            let message = err.to_string();
            assert!(
                message.contains("package test-pkg v1.0.0 is refused"),
                "{message}"
            );
            assert!(message.contains("task 'train_model'"), "{message}");
            assert!(message.contains("pool 'gpu'"), "{message}");

            // The reason is on the package row, where a failed build is read.
            let refused = registry.refused.lock().unwrap();
            assert_eq!(refused.len(), 1);
            assert_eq!(refused[0].0, metadata.id);
            assert!(
                refused[0].1.contains("task 'train_model'"),
                "{}",
                refused[0].1
            );

            // The check got the reconciler's tenant, and only the task that
            // declares something.
            let asked = check.asked.lock().unwrap();
            assert_eq!(asked.len(), 1);
            assert_eq!(asked[0].0, "acme");
            assert_eq!(asked[0].1.len(), 1);
            assert_eq!(asked[0].1[0].task_id, "train_model");
        }

        #[tokio::test]
        async fn tasks_of_known_pools_pass_and_nothing_is_recorded() {
            let registry = Arc::new(RefusalRecorder::default());
            let check = Arc::new(KnownPools::default());
            let reconciler = reconciler(registry.clone(), Some(check));
            let namespaces = register(
                &reconciler,
                &[
                    ("big", in_pool("large", "24Gi")),
                    ("small", in_pool("default", "512Mi")),
                ],
            );
            reconciler
                .check_task_placement(&make_test_metadata(), &namespaces)
                .await
                .expect("the package loads");
            assert!(registry.refused.lock().unwrap().is_empty());
        }

        /// A package from before placements (no pool, no request) loads
        /// with no check.
        #[tokio::test]
        async fn a_package_that_declares_nothing_is_not_checked() {
            let registry = Arc::new(RefusalRecorder::default());
            let check = Arc::new(KnownPools::default());
            let reconciler = reconciler(registry.clone(), Some(check.clone()));
            let inline_only = TaskPlacement {
                inline: true,
                ..Default::default()
            };
            let namespaces = register(
                &reconciler,
                &[("a", TaskPlacement::default()), ("b", inline_only)],
            );
            reconciler
                .check_task_placement(&make_test_metadata(), &namespaces)
                .await
                .expect("the package loads");
            assert!(check.asked.lock().unwrap().is_empty());
            assert!(registry.refused.lock().unwrap().is_empty());
        }

        /// A process with no check (an embedded runner, the daemon) loads
        /// every package.
        #[tokio::test]
        async fn with_no_check_every_package_loads() {
            let registry = Arc::new(RefusalRecorder::default());
            let reconciler = reconciler(registry.clone(), None);
            let namespaces = register(&reconciler, &[("train_model", in_pool("gpu", "8Gi"))]);
            reconciler
                .check_task_placement(&make_test_metadata(), &namespaces)
                .await
                .expect("the package loads");
            assert!(registry.refused.lock().unwrap().is_empty());
        }
    }

    // ── CLOACINA-T-1229: a host that runs no computation graphs ──────────────

    mod no_computation_graphs {
        use super::*;

        /// Packs a Python graph package into `dir`, in the layout of
        /// `cloacinactl package new --kind graph`.
        fn write_graph_package(dir: &std::path::Path, name: &str) {
            let src = tempfile::TempDir::new().unwrap();
            let pkg = src.path().join(name);
            std::fs::create_dir_all(pkg.join(format!("workflow/{name}"))).unwrap();
            std::fs::write(
                pkg.join("package.toml"),
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\
                     interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
                     extension = \"cloacina\"\n\n[metadata]\nlanguage = \"python\"\n\
                     graph_name = \"{name}\"\nentry_module = \"{name}.graph\"\n"
                ),
            )
            .unwrap();
            std::fs::write(pkg.join(format!("workflow/{name}/__init__.py")), "").unwrap();
            std::fs::write(
                pkg.join(format!("workflow/{name}/graph.py")),
                "raise RuntimeError('the package code must not run')\n",
            )
            .unwrap();
            let out = dir.join(format!("{name}-0.1.0.cloacina"));
            fidius_core::package::pack_package(&pkg, Some(&out)).unwrap();
        }

        fn reconciler(dir: &std::path::Path, no_graphs: Option<&str>) -> RegistryReconciler {
            let registry = Arc::new(FilesystemWorkflowRegistry::new(vec![dir.to_path_buf()]));
            let config = ReconcilerConfig {
                no_computation_graphs: no_graphs.map(str::to_string),
                ..ReconcilerConfig::default()
            };
            let (_tx, rx) = tokio::sync::watch::channel(false);
            RegistryReconciler::new(registry, config, rx)
                .expect("create reconciler")
                .with_runtime(Arc::new(Runtime::empty()))
        }

        #[tokio::test]
        async fn a_graph_package_is_refused_with_the_reason_and_not_tried_again() {
            let dir = tempfile::TempDir::new().unwrap();
            write_graph_package(dir.path(), "pygraph");
            let reconciler = reconciler(dir.path(), Some("this host has no graph support"));

            let first = reconciler.reconcile().await.expect("reconcile");
            assert!(first.packages_loaded.is_empty());
            assert_eq!(
                first.packages_failed.len(),
                1,
                "{:?}",
                first.packages_failed
            );
            let message = &first.packages_failed[0].1;
            assert!(
                message.contains(
                    "package pygraph v0.1.0 is refused: it declares the computation graph \
                     'pygraph', and this host has no graph support"
                ),
                "{message}"
            );

            // The next pass does not try the refused version again.
            let second = reconciler.reconcile().await.expect("reconcile");
            assert!(
                second.packages_failed.is_empty(),
                "{:?}",
                second.packages_failed
            );
            assert!(second.packages_loaded.is_empty());

            // A package that leaves the directory is forgotten: a new copy is
            // tried, and refused, once more.
            std::fs::remove_file(dir.path().join("pygraph-0.1.0.cloacina")).unwrap();
            let gone = reconciler.reconcile().await.expect("reconcile");
            assert!(gone.packages_failed.is_empty());
            write_graph_package(dir.path(), "pygraph");
            let again = reconciler.reconcile().await.expect("reconcile");
            assert_eq!(
                again.packages_failed.len(),
                1,
                "{:?}",
                again.packages_failed
            );
        }

        /// CLOACINA-T-1230: a host that runs no Rust packages refuses one
        /// with the reason, before it looks for a library, and only once.
        #[tokio::test]
        async fn a_rust_package_is_refused_with_the_reason_and_not_tried_again() {
            let dir = tempfile::TempDir::new().unwrap();
            let src = tempfile::TempDir::new().unwrap();
            let pkg = src.path().join("rswf");
            std::fs::create_dir_all(pkg.join("src")).unwrap();
            std::fs::write(
                pkg.join("package.toml"),
                "[package]\nname = \"rswf\"\nversion = \"0.1.0\"\n\
                 interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
                 extension = \"cloacina\"\n\n[metadata]\nlanguage = \"rust\"\n\
                 workflow_name = \"rswf\"\n",
            )
            .unwrap();
            std::fs::write(pkg.join("src/lib.rs"), "// stub").unwrap();
            fidius_core::package::pack_package(&pkg, Some(&dir.path().join("rswf.cloacina")))
                .unwrap();
            let registry = Arc::new(FilesystemWorkflowRegistry::new(vec![
                dir.path().to_path_buf(),
            ]));
            let config = ReconcilerConfig {
                no_rust_packages: Some("this host builds no Rust".to_string()),
                ..ReconcilerConfig::default()
            };
            let (_tx, rx) = tokio::sync::watch::channel(false);
            let reconciler = RegistryReconciler::new(registry, config, rx).unwrap();

            let first = reconciler.reconcile().await.expect("reconcile");
            assert_eq!(
                first.packages_failed.len(),
                1,
                "{:?}",
                first.packages_failed
            );
            let message = &first.packages_failed[0].1;
            assert!(
                message.contains(
                    "package rswf v0.1.0 is refused: it is a Rust package, and this host \
                     builds no Rust"
                ),
                "{message}"
            );
            let second = reconciler.reconcile().await.expect("reconcile");
            assert!(second.packages_failed.is_empty());
        }

        /// The server and embedded rule (CLOACINA-T-1153) stays: with the
        /// setting off, the reconciler does not refuse a graph package for its graph.
        #[tokio::test]
        async fn with_the_setting_off_a_graph_package_is_not_refused_for_its_graph() {
            let dir = tempfile::TempDir::new().unwrap();
            write_graph_package(dir.path(), "pygraph");
            let reconciler = reconciler(dir.path(), None);

            let result = reconciler.reconcile().await.expect("reconcile");
            for (_, message) in &result.packages_failed {
                assert!(!message.contains("is refused"), "{message}");
            }
        }
    }

    fn make_test_metadata() -> WorkflowMetadata {
        WorkflowMetadata {
            id: Uuid::new_v4(),
            registry_id: Uuid::new_v4(),
            workflow_name: "test-workflow".to_string(),
            package_name: "test-pkg".to_string(),
            version: "1.0.0".to_string(),
            description: Some("Test package".to_string()),
            author: None,
            tasks: vec![],
            task_graph: vec![],
            schedules: vec![],
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            paused: false,
            declared_params: vec![],
            declared_surfaces: vec![],
            workflow_triggers: vec![],
        }
    }

    fn make_cloacina_metadata() -> cloacina_workflow_plugin::CloacinaMetadata {
        cloacina_workflow_plugin::CloacinaMetadata {
            workflow_name: Some("test-workflow".to_string()),
            graph_name: None,
            language: "python".to_string(),
            description: Some("Test".to_string()),
            author: None,
            requires_python: None,
            entry_module: Some("test.tasks".to_string()),
            reaction_mode: None,
            input_strategy: None,
            accumulators: Vec::new(),
            providers: Default::default(),
            vendored: None,
            source: None,
            build: None,
        }
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0554 Phase 2: build_view_python adapter tests
    // -----------------------------------------------------------------------

    fn empty_pre_snapshots() -> (
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
    ) {
        (
            std::collections::HashSet::new(),
            std::collections::HashSet::new(),
            std::collections::HashSet::new(),
        )
    }

    #[tokio::test]
    #[serial]
    async fn build_view_python_returns_empty_view_for_unloaded_runtime() {
        let reconciler = make_test_reconciler();
        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("empty-pkg", &pre_r, &pre_t, &pre_g, &[]);
        assert!(view.reactors.is_empty());
        assert!(view.triggers.is_empty());
        assert!(view.graph.is_none());
    }

    #[tokio::test]
    #[serial]
    async fn build_view_python_emits_wire_format_for_runtime_reactor() {
        let reconciler = make_test_reconciler();
        let runtime = runtime_of(&reconciler);
        runtime.register_reactor("py_reactor".to_string(), || {
            cloacina_computation_graph::ReactorRegistration {
                name: "py_reactor".to_string(),
                accumulator_names: vec!["src_a".to_string(), "src_b".to_string()],
                accumulator_specs: vec![],
                reaction_mode: cloacina_computation_graph::ReactionMode::WhenAny,
                criteria_accumulators: vec![],
                constructor: None,
            }
        });

        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("py-pkg", &pre_r, &pre_t, &pre_g, &[]);
        assert_eq!(view.reactors.len(), 1);
        let r = &view.reactors[0];
        assert_eq!(r.name, "py_reactor");
        assert_eq!(r.package_name, "py-pkg");
        assert_eq!(r.reaction_mode, "when_any");
        let acc_names: Vec<&str> = r.accumulators.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(acc_names, vec!["src_a", "src_b"]);
        assert!(
            r.accumulators
                .iter()
                .all(|a| a.accumulator_type == "passthrough")
        );
    }

    #[tokio::test]
    #[serial]
    async fn build_view_python_skips_pre_snapshot_entries() {
        let reconciler = make_test_reconciler();
        let runtime = runtime_of(&reconciler);
        runtime.register_reactor("preexisting".to_string(), || {
            cloacina_computation_graph::ReactorRegistration {
                name: "preexisting".to_string(),
                accumulator_names: vec!["x".to_string()],
                accumulator_specs: vec![],
                reaction_mode: cloacina_computation_graph::ReactionMode::WhenAny,
                criteria_accumulators: vec![],
                constructor: None,
            }
        });

        let mut pre_r = std::collections::HashSet::new();
        pre_r.insert("preexisting".to_string());
        let (_, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("py-pkg", &pre_r, &pre_t, &pre_g, &[]);
        assert!(
            view.reactors.is_empty(),
            "pre-snapshot reactors must not appear in the diff view"
        );
    }

    #[tokio::test]
    #[serial]
    async fn build_view_python_folds_accumulator_overrides() {
        let reconciler = make_test_reconciler();
        let runtime = runtime_of(&reconciler);
        runtime.register_reactor("py_reactor".to_string(), || {
            cloacina_computation_graph::ReactorRegistration {
                name: "py_reactor".to_string(),
                accumulator_names: vec!["topic_a".to_string()],
                accumulator_specs: vec![],
                reaction_mode: cloacina_computation_graph::ReactionMode::WhenAll,
                criteria_accumulators: vec![],
                constructor: None,
            }
        });

        let mut config = std::collections::HashMap::new();
        config.insert("topic".to_string(), "events".to_string());
        let overrides = vec![cloacina_workflow_plugin::types::AccumulatorConfig {
            name: "topic_a".to_string(),
            accumulator_type: "stream".to_string(),
            config,
        }];

        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("py-pkg", &pre_r, &pre_t, &pre_g, &overrides);
        assert_eq!(view.reactors.len(), 1);
        let acc = &view.reactors[0].accumulators[0];
        assert_eq!(acc.name, "topic_a");
        assert_eq!(acc.accumulator_type, "stream");
        assert_eq!(acc.config.get("topic").map(|s| s.as_str()), Some("events"));
        assert_eq!(view.reactors[0].reaction_mode, "when_all");
    }

    /// CLOACINA-T-0839: an AUTHORED accumulator spec on the runtime registration
    /// (for example Python's `@cloaca.state_accumulator(capacity=5)`) must reach
    /// the view when no manifest override exists. Before, it became a
    /// passthrough with no warning. A manifest override still wins.
    #[tokio::test]
    async fn build_view_python_honors_authored_accumulator_specs() {
        let reconciler = make_test_reconciler();
        let runtime = runtime_of(&reconciler);
        runtime.register_reactor("py_state_rx".to_string(), || {
            let mut config = std::collections::HashMap::new();
            config.insert("capacity".to_string(), "5".to_string());
            cloacina_computation_graph::ReactorRegistration {
                name: "py_state_rx".to_string(),
                accumulator_names: vec!["py_window".to_string(), "overridden".to_string()],
                accumulator_specs: vec![
                    cloacina_computation_graph::AccumulatorSpec {
                        name: "py_window".to_string(),
                        accumulator_type: "state".to_string(),
                        config,
                    },
                    cloacina_computation_graph::AccumulatorSpec {
                        name: "overridden".to_string(),
                        accumulator_type: "state".to_string(),
                        config: Default::default(),
                    },
                ],
                reaction_mode: cloacina_computation_graph::ReactionMode::WhenAny,
                criteria_accumulators: vec![],
                constructor: None,
            }
        });

        // Deployment override on the SECOND accumulator — it must beat the
        // authored spec; the first accumulator uses its authored spec.
        let overrides = vec![cloacina_workflow_plugin::types::AccumulatorConfig {
            name: "overridden".to_string(),
            accumulator_type: "passthrough".to_string(),
            config: Default::default(),
        }];

        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("py-pkg", &pre_r, &pre_t, &pre_g, &overrides);
        assert_eq!(view.reactors.len(), 1);
        let accs = &view.reactors[0].accumulators;
        let window = accs.iter().find(|a| a.name == "py_window").unwrap();
        assert_eq!(
            window.accumulator_type, "state",
            "authored spec must not degrade to passthrough"
        );
        assert_eq!(window.config.get("capacity").map(|s| s.as_str()), Some("5"));
        let overridden = accs.iter().find(|a| a.name == "overridden").unwrap();
        assert_eq!(
            overridden.accumulator_type, "passthrough",
            "manifest override must beat the authored spec"
        );
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0688: cron-trigger reconciler-path (Rust↔Python parity).
    //
    // `@cloaca.trigger(on=, cron=)` produces a runtime `Trigger` whose
    // `cron_expression()`/`workflow_name()` are overridden (see
    // `PythonTriggerWrapper`). These tests drive the host-side path that
    // consumes that: `build_view_python` must emit a `TriggerPackageMetadata`
    // carrying `cron_expression: Some(...)` + the `workflow_name` binding, and
    // `step_load_cron_triggers` must select only cron-bearing triggers and
    // register them against their TARGET workflow.
    // -----------------------------------------------------------------------

    /// A minimal cron `Trigger` impl, in the shape that `PythonTriggerWrapper`
    /// shows to the reconciler. It has a name that differs from its target
    /// workflow, an overridden `cron_expression()` and an overridden `workflow_name()`.
    #[derive(Debug)]
    struct MockCronTrigger {
        name: String,
        workflow: String,
        cron: String,
        timezone: Option<String>,
        catchup: Option<String>,
        max_active_runs: Option<u32>,
    }

    #[async_trait::async_trait]
    impl cloacina_workflow::Trigger for MockCronTrigger {
        fn name(&self) -> &str {
            &self.name
        }
        fn poll_interval(&self) -> std::time::Duration {
            // Ignored for cron triggers; reconciler routes by cron_expression().
            std::time::Duration::from_secs(60)
        }
        fn allow_concurrent(&self) -> bool {
            false
        }
        async fn poll(
            &self,
        ) -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
            Ok(cloacina_workflow::TriggerResult::Skip)
        }
        fn cron_expression(&self) -> Option<String> {
            Some(self.cron.clone())
        }
        fn cron_timezone(&self) -> Option<String> {
            self.timezone.clone()
        }
        fn cron_catchup_policy(&self) -> Option<String> {
            self.catchup.clone()
        }
        fn cron_max_active_runs(&self) -> Option<u32> {
            self.max_active_runs
        }
        fn workflow_name(&self) -> &str {
            &self.workflow
        }
    }

    /// A custom-poll trigger (no cron expression). It tests the `None` branch,
    /// to show that `step_load_cron_triggers` ignores it.
    #[derive(Debug)]
    struct MockPollTrigger {
        name: String,
    }

    #[async_trait::async_trait]
    impl cloacina_workflow::Trigger for MockPollTrigger {
        fn name(&self) -> &str {
            &self.name
        }
        fn poll_interval(&self) -> std::time::Duration {
            std::time::Duration::from_secs(30)
        }
        fn allow_concurrent(&self) -> bool {
            true
        }
        async fn poll(
            &self,
        ) -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
            Ok(cloacina_workflow::TriggerResult::Skip)
        }
        // cron_expression() / workflow_name() default (None / "").
    }

    /// An in-memory cron registrar that records each `register_cron_workflow`
    /// call. So a test can check what the reconciler sent to the cron path,
    /// with no database.
    #[derive(Default)]
    struct RecordingCronRegistrar {
        calls: std::sync::Mutex<Vec<(String, String, String)>>,
        /// The options of each `register_cron_workflow_with_options` call
        /// (CLOACINA-T-1020).
        options: std::sync::Mutex<Vec<crate::models::schedule::CronScheduleOptions>>,
        /// The schedule ids given to `unregister_cron_workflow` (CLOACINA-T-0918).
        /// With them, a test checks the rollback of schedule rows after a failed load.
        unregisters: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl crate::registry::reconciler::CronWorkflowRegistrar for RecordingCronRegistrar {
        async fn register_cron_workflow(
            &self,
            workflow_name: &str,
            cron_expression: &str,
            timezone: &str,
        ) -> Result<String, String> {
            let mut calls = self.calls.lock().unwrap();
            calls.push((
                workflow_name.to_string(),
                cron_expression.to_string(),
                timezone.to_string(),
            ));
            Ok(format!("schedule-{}", calls.len()))
        }
        async fn register_cron_workflow_with_options(
            &self,
            workflow_name: &str,
            cron_expression: &str,
            timezone: &str,
            options: &crate::models::schedule::CronScheduleOptions,
        ) -> Result<String, String> {
            self.options.lock().unwrap().push(options.clone());
            self.register_cron_workflow(workflow_name, cron_expression, timezone)
                .await
        }
        async fn unregister_cron_workflow(&self, schedule_id: &str) -> Result<(), String> {
            self.unregisters
                .lock()
                .unwrap()
                .push(schedule_id.to_string());
            Ok(())
        }
        // register_poll_trigger uses the trait default (errors loudly); the
        // cron path under test never calls it.
    }

    #[tokio::test]
    #[serial]
    async fn build_view_python_emits_cron_metadata_for_runtime_trigger() {
        let reconciler = make_test_reconciler();
        let runtime = runtime_of(&reconciler);
        runtime.register_trigger("nightly_cron".to_string(), || {
            Arc::new(MockCronTrigger {
                name: "nightly_cron".to_string(),
                workflow: "etl_workflow".to_string(),
                cron: "0 0 * * *".to_string(),
                timezone: None,
                catchup: None,
                max_active_runs: None,
            })
        });

        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("cron-pkg", &pre_r, &pre_t, &pre_g, &[]);

        assert_eq!(view.triggers.len(), 1, "one runtime trigger expected");
        let t = &view.triggers[0];
        assert_eq!(t.name, "nightly_cron");
        assert_eq!(t.package_name, "cron-pkg");
        // The two new RUNTIME-wired fields: cron expression + workflow binding.
        assert_eq!(
            t.cron_expression.as_deref(),
            Some("0 0 * * *"),
            "build_view_python must carry the runtime trigger's cron_expression()"
        );
        assert_eq!(
            t.workflow_name, "etl_workflow",
            "build_view_python must carry the runtime trigger's workflow_name() binding"
        );
        assert!(!t.allow_concurrent);
    }

    #[tokio::test]
    #[serial]
    async fn step_load_cron_triggers_selects_cron_bearing_triggers() {
        let registrar = Arc::new(RecordingCronRegistrar::default());
        let reconciler = make_test_reconciler().with_cron_registrar(registrar.clone());
        let runtime = runtime_of(&reconciler);

        // One cron trigger (should be registered) + one custom-poll trigger
        // (cron_expression() == None, must be ignored by the cron step).
        runtime.register_trigger("nightly_cron".to_string(), || {
            Arc::new(MockCronTrigger {
                name: "nightly_cron".to_string(),
                workflow: "etl_workflow".to_string(),
                cron: "0 0 * * *".to_string(),
                timezone: None,
                catchup: None,
                max_active_runs: None,
            })
        });
        runtime.register_trigger("file_watch".to_string(), || {
            Arc::new(MockPollTrigger {
                name: "file_watch".to_string(),
            })
        });

        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("cron-pkg", &pre_r, &pre_t, &pre_g, &[]);
        assert_eq!(
            view.triggers.len(),
            2,
            "both triggers should be in the view"
        );

        let metadata = make_test_metadata();
        let ids = reconciler
            .step_load_cron_triggers(&metadata, &view)
            .await
            .expect("step_load_cron_triggers should succeed");

        // Exactly one cron schedule registered (the custom-poll one is skipped).
        assert_eq!(
            ids.len(),
            1,
            "only the cron-bearing trigger should register"
        );

        let calls = registrar.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        // Registered against the TARGET workflow (workflow_name), not the
        // trigger's own name — and carrying the cron expression + UTC tz.
        assert_eq!(
            calls[0],
            (
                "etl_workflow".to_string(),
                "0 0 * * *".to_string(),
                "UTC".to_string()
            )
        );
    }

    /// CLOACINA-T-1019: the load registers a packaged cron schedule in the
    /// timezone of its trigger, not always in UTC.
    #[tokio::test]
    #[serial]
    async fn step_load_cron_triggers_uses_the_trigger_timezone() {
        let registrar = Arc::new(RecordingCronRegistrar::default());
        let reconciler = make_test_reconciler().with_cron_registrar(registrar.clone());
        let runtime = runtime_of(&reconciler);
        runtime.register_trigger("morning_report".to_string(), || {
            Arc::new(MockCronTrigger {
                name: "morning_report".to_string(),
                workflow: "report_workflow".to_string(),
                cron: "0 9 * * *".to_string(),
                timezone: Some("America/New_York".to_string()),
                catchup: None,
                max_active_runs: None,
            })
        });

        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("cron-pkg", &pre_r, &pre_t, &pre_g, &[]);
        assert_eq!(view.triggers.len(), 1);
        assert_eq!(
            view.triggers[0].timezone.as_deref(),
            Some("America/New_York"),
            "the view must carry the trigger's cron_timezone()"
        );

        let metadata = make_test_metadata();
        let ids = reconciler
            .step_load_cron_triggers(&metadata, &view)
            .await
            .expect("step_load_cron_triggers should succeed");
        assert_eq!(ids.len(), 1);

        let calls = registrar.calls.lock().unwrap();
        assert_eq!(
            calls[0],
            (
                "report_workflow".to_string(),
                "0 9 * * *".to_string(),
                "America/New_York".to_string()
            )
        );
    }

    /// CLOACINA-T-1020: the catch-up policy and the limit on active runs
    /// that a trigger declares reach the registrar. A trigger that declares
    /// none sends none, and a wrong value registers nothing.
    #[tokio::test]
    #[serial]
    async fn step_load_cron_triggers_carries_the_declared_catchup_policy() {
        use crate::models::schedule::{CatchupPolicy, CronScheduleOptions};

        let registrar = Arc::new(RecordingCronRegistrar::default());
        let reconciler = make_test_reconciler().with_cron_registrar(registrar.clone());
        let runtime = runtime_of(&reconciler);
        for (name, catchup, max_active_runs) in [
            ("a_history", Some("run_all"), Some(4)),
            ("b_plain", None, None),
            ("c_typo", Some("all"), None),
            ("d_zero", None, Some(0)),
        ] {
            runtime.register_trigger(name.to_string(), move || {
                Arc::new(MockCronTrigger {
                    name: name.to_string(),
                    workflow: format!("{name}_workflow"),
                    cron: "0 * * * *".to_string(),
                    timezone: None,
                    catchup: catchup.map(str::to_string),
                    max_active_runs,
                })
            });
        }

        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("cron-pkg", &pre_r, &pre_t, &pre_g, &[]);
        let mut declared: Vec<(String, Option<String>, Option<u32>)> = view
            .triggers
            .iter()
            .map(|t| (t.name.clone(), t.catchup_policy.clone(), t.max_active_runs))
            .collect();
        declared.sort();
        assert_eq!(
            declared,
            vec![
                (
                    "a_history".to_string(),
                    Some("run_all".to_string()),
                    Some(4)
                ),
                ("b_plain".to_string(), None, None),
                ("c_typo".to_string(), Some("all".to_string()), None),
                ("d_zero".to_string(), None, Some(0)),
            ],
            "the view must carry cron_catchup_policy() and cron_max_active_runs()"
        );

        let ids = reconciler
            .step_load_cron_triggers(&make_test_metadata(), &view)
            .await
            .expect("step_load_cron_triggers should succeed");
        assert_eq!(
            ids.len(),
            2,
            "a trigger with a wrong policy or a limit of 0 is skipped"
        );

        let mut registered: Vec<(String, CronScheduleOptions)> = registrar
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.0.clone())
            .zip(registrar.options.lock().unwrap().iter().cloned())
            .collect();
        registered.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            registered,
            vec![
                (
                    "a_history_workflow".to_string(),
                    CronScheduleOptions {
                        catchup_policy: Some(CatchupPolicy::RunAll),
                        max_active_runs: Some(4),
                    }
                ),
                (
                    "b_plain_workflow".to_string(),
                    CronScheduleOptions::default()
                ),
            ]
        );
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0554 Phase 2 + CLOACINA-T-0553 deferred AC: cross-package contract validation
    // and reverse-order unload pipeline e2e (in-crate scaffolding).
    // -----------------------------------------------------------------------

    use crate::computation_graph::reactor::{InputStrategy, ReactionCriteria};
    use crate::computation_graph::registry::EndpointRegistry;
    use crate::computation_graph::scheduler::{AccumulatorDeclaration, ComputationGraphScheduler};

    fn make_test_view_with_subscriber_graph(
        package_name: &str,
        upstream_reactor: &str,
        subscriber_accumulators: Vec<&str>,
    ) -> PackageLoadView {
        use cloacina_workflow_plugin::{GraphPackageMetadata, types::AccumulatorDeclarationEntry};
        let accumulators: Vec<AccumulatorDeclarationEntry> = subscriber_accumulators
            .into_iter()
            .map(|n| AccumulatorDeclarationEntry {
                name: n.to_string(),
                accumulator_type: "passthrough".to_string(),
                config: Default::default(),
            })
            .collect();
        PackageLoadView {
            triggers: vec![],
            reactors: vec![],
            graph: Some(GraphPackageMetadata {
                graph_name: format!("{}_graph", package_name),
                package_name: package_name.to_string(),
                reaction_mode: "when_any".to_string(),
                input_strategy: "latest".to_string(),
                accumulators,
                trigger_reactor: Some(upstream_reactor.to_string()),
                graph_data_json: None,
            }),
        }
    }

    async fn load_publishing_reactor_into_scheduler(
        scheduler: &Arc<ComputationGraphScheduler>,
        reactor_name: &str,
        accumulators: &[&str],
    ) {
        use crate::computation_graph::packaging_bridge::PassthroughAccumulatorFactory;
        let acc_decls: Vec<AccumulatorDeclaration> = accumulators
            .iter()
            .map(|n| AccumulatorDeclaration {
                name: n.to_string(),
                factory: Arc::new(PassthroughAccumulatorFactory),
            })
            .collect();
        scheduler
            .load_reactor(
                reactor_name.to_string(),
                acc_decls,
                ReactionCriteria::WhenAny,
                InputStrategy::Latest,
                Some("public".to_string()),
                vec![],
                None,
            )
            .await
            .expect("publishing reactor should load");
    }

    /// Returns the declaration of a graph from a library, as a package load makes it.
    fn from_library(
        library: &'static [u8],
    ) -> impl FnOnce(
        &cloacina_workflow_plugin::GraphPackageMetadata,
    ) -> Result<
        crate::computation_graph::scheduler::ComputationGraphDeclaration,
        String,
    > {
        move |graph| {
            crate::computation_graph::packaging_bridge::try_build_declaration_from_ffi_in(
                graph, library, None,
            )
        }
    }

    /// Returns the declaration of a graph whose function completes with no
    /// output. It is for a test of the load rules, which opens no library.
    fn no_code(
        graph: &cloacina_workflow_plugin::GraphPackageMetadata,
    ) -> Result<crate::computation_graph::scheduler::ComputationGraphDeclaration, String> {
        crate::computation_graph::packaging_bridge::declaration_with_graph_fn(
            graph,
            Arc::new(|_cache| {
                Box::pin(async { cloacina_computation_graph::GraphResult::completed(Vec::new()) })
            }),
            None,
        )
    }

    fn make_reconciler_with_scheduler(
        scheduler: Arc<ComputationGraphScheduler>,
    ) -> RegistryReconciler {
        let registry = Arc::new(FilesystemWorkflowRegistry::new(vec![]));
        let config = ReconcilerConfig::default();
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let reconciler = RegistryReconciler::new(registry, config, rx)
            .expect("Failed to create test reconciler")
            .with_runtime(Arc::new(Runtime::empty()));
        reconciler.with_graph_scheduler(scheduler)
    }

    #[tokio::test]
    #[serial]
    async fn cross_package_contract_mismatch_rejects_with_named_accumulators() {
        let endpoint_registry = EndpointRegistry::new();
        let scheduler = Arc::new(ComputationGraphScheduler::new(endpoint_registry));
        load_publishing_reactor_into_scheduler(&scheduler, "shared_rx", &["alpha", "beta"]).await;

        let reconciler = make_reconciler_with_scheduler(scheduler.clone());
        let metadata = WorkflowMetadata {
            package_name: "subscriber-mismatched".to_string(),
            ..make_test_metadata()
        };
        let view = make_test_view_with_subscriber_graph(
            "subscriber-mismatched",
            "shared_rx",
            vec!["alpha", "gamma"],
        );
        let manifest = make_cloacina_metadata();

        let err = reconciler
            .step_load_reactor_bound_cgs(&metadata, &view, &manifest, from_library(b""), None)
            .await
            .expect_err("subscriber declaring accumulator outside upstream contract must error");
        let msg = format!("{:?}", err);
        assert!(
            msg.contains("subscriber-mismatched"),
            "error must name the offending package: {}",
            msg
        );
        assert!(
            msg.contains("shared_rx"),
            "error must name the upstream reactor: {}",
            msg
        );
        assert!(
            msg.contains("gamma"),
            "error must name the missing accumulator: {}",
            msg
        );

        scheduler.shutdown_all().await;
    }

    #[tokio::test]
    #[serial]
    async fn cross_package_subscriber_before_publisher_rejects_with_clear_error() {
        let endpoint_registry = EndpointRegistry::new();
        let scheduler = Arc::new(ComputationGraphScheduler::new(endpoint_registry));
        // No publisher loaded; subscriber arrives first.

        let reconciler = make_reconciler_with_scheduler(scheduler.clone());
        let metadata = WorkflowMetadata {
            package_name: "subscriber-orphan".to_string(),
            ..make_test_metadata()
        };
        let view =
            make_test_view_with_subscriber_graph("subscriber-orphan", "missing_rx", vec!["alpha"]);
        let manifest = make_cloacina_metadata();

        let err = reconciler
            .step_load_reactor_bound_cgs(&metadata, &view, &manifest, from_library(b""), None)
            .await
            .expect_err("subscriber-before-publisher must error fast, no pending bindings");
        let msg = format!("{:?}", err);
        assert!(
            msg.contains("subscriber-orphan"),
            "error names package: {}",
            msg
        );
        assert!(
            msg.contains("missing_rx"),
            "error names the missing reactor: {}",
            msg
        );
        assert!(
            msg.contains("publishing package must load before"),
            "error suggests load-order remediation: {}",
            msg
        );

        scheduler.shutdown_all().await;
    }

    #[tokio::test]
    #[serial]
    async fn cross_package_subscriber_in_same_package_skips_validation() {
        // When the subscriber declares its own reactor (publisher is in the
        // same package), the cross-package pre-validation must NOT fire —
        // the reactor has not been loaded yet at the moment step_load_
        // reactor_bound_cgs runs (step 3 ran earlier in the pipeline, but
        // the test path here does not include step 3). The validation must
        // detect "publisher_in_same_package" via view.reactors and skip.
        use cloacina_workflow_plugin::{
            GraphPackageMetadata, ReactorPackageMetadata, types::AccumulatorDeclarationEntry,
        };
        let endpoint_registry = EndpointRegistry::new();
        let scheduler = Arc::new(ComputationGraphScheduler::new(endpoint_registry));
        let reconciler = make_reconciler_with_scheduler(scheduler.clone());

        let metadata = WorkflowMetadata {
            package_name: "self-publisher".to_string(),
            ..make_test_metadata()
        };
        let view = PackageLoadView {
            triggers: vec![],
            reactors: vec![ReactorPackageMetadata {
                name: "self_rx".to_string(),
                package_name: "self-publisher".to_string(),
                reaction_mode: "when_any".to_string(),
                accumulators: vec![],
                criteria_accumulators: vec![],
                member: None,
            }],
            graph: Some(GraphPackageMetadata {
                graph_name: "self_graph".to_string(),
                package_name: "self-publisher".to_string(),
                reaction_mode: "when_any".to_string(),
                input_strategy: "latest".to_string(),
                accumulators: vec![AccumulatorDeclarationEntry {
                    name: "any_acc".to_string(),
                    accumulator_type: "passthrough".to_string(),
                    config: Default::default(),
                }],
                trigger_reactor: Some("self_rx".to_string()),
                graph_data_json: None,
            }),
        };
        let manifest = make_cloacina_metadata();

        // Even though the upstream "self_rx" has not been loaded into
        // the scheduler, the validation must skip because the publisher
        // appears in view.reactors. The downstream `load_graph` call
        // will spin its own reactor instance via the bundled-form path.
        // No library: an empty one fails the load (CLOACINA-T-1153).
        let result = reconciler
            .step_load_reactor_bound_cgs(&metadata, &view, &manifest, no_code, None)
            .await;
        assert!(
            result.is_ok(),
            "self-publishing graph must skip cross-package validation; got {:?}",
            result
        );

        scheduler.shutdown_all().await;
    }

    #[tokio::test]
    #[serial]
    async fn unload_package_rejects_when_subscribers_remain_bound() {
        // Reverse-order unload pipeline with CLOACINA-T-0544 M4 reject-with-bound-
        // subscribers guard: a publisher package owns reactor R; a
        // subscriber from a different package binds to R. Attempting to
        // unload the publisher first must surface a clean
        // RegistrationFailed naming the publisher + R.
        use crate::registry::reconciler::PackageState;
        use crate::registry::types::WorkflowPackageId;

        let endpoint_registry = EndpointRegistry::new();
        let scheduler = Arc::new(ComputationGraphScheduler::new(endpoint_registry));
        load_publishing_reactor_into_scheduler(&scheduler, "owned_rx", &["alpha"]).await;

        // Bind a subscriber graph from another package to the reactor
        // (simulating the cross-package fan-out path).
        let graph_fn: crate::computation_graph::reactor::CompiledGraphFn = Arc::new(|_cache| {
            Box::pin(async { cloacina_computation_graph::GraphResult::completed(vec![]) })
        });
        scheduler
            .bind_graph_to_reactor(
                "subscriber_graph".to_string(),
                "owned_rx".to_string(),
                crate::tenant_scope::TenantScope::tenant("public"),
                graph_fn,
            )
            .await
            .expect("subscriber should bind to publisher's reactor");

        let reconciler = make_reconciler_with_scheduler(scheduler.clone());

        // Manually insert publisher PackageState (the package owns
        // owned_rx via reactor_names).
        let publisher_id: WorkflowPackageId = uuid::Uuid::new_v4();
        let publisher_state = PackageState {
            metadata: WorkflowMetadata {
                package_name: "publisher-pkg".to_string(),
                ..make_test_metadata()
            },
            task_namespaces: vec![],
            workflow_name: None,
            trigger_names: vec![],
            graph_name: None,
            reactor_names: vec!["owned_rx".to_string()],
            cron_schedule_ids: vec![],
            triggerless_graph_names: vec![],
        };
        reconciler
            .loaded_packages
            .write()
            .await
            .insert(publisher_id, publisher_state);

        let err = reconciler
            .unload_package(publisher_id)
            .await
            .expect_err("unload must reject while subscribers remain bound");
        let msg = format!("{:?}", err);
        assert!(
            msg.contains("publisher-pkg"),
            "error must name the publisher package: {}",
            msg
        );
        assert!(
            msg.contains("owned_rx"),
            "error must name the reactor with bound subscribers: {}",
            msg
        );
        assert!(
            msg.contains("unload subscribers first"),
            "error must instruct operator on unload order: {}",
            msg
        );
        // CLOACINA-T-1242: one piece of advice, not the scheduler's too.
        assert!(
            !msg.contains("unbind them first"),
            "error must not give two pieces of advice: {}",
            msg
        );

        // Sanity-check that the reactor is still loaded.
        assert!(
            scheduler
                .reactor_accumulator_names(
                    "owned_rx",
                    crate::tenant_scope::TenantScope::tenant("public")
                )
                .await
                .is_some(),
            "reactor must still exist after rejected unload"
        );

        // CLOACINA-T-0918: the REJECTED unload must keep tracking state so
        // the next reconcile cycle retries. Before the fix, the
        // PackageState was removed up front and never restored — the
        // guard-blocked reactor ran forever as an untracked ghost.
        {
            let loaded = reconciler.loaded_packages.read().await;
            let residual = loaded
                .get(&publisher_id)
                .expect("rejected unload must keep the package tracked for retry");
            assert_eq!(
                residual.reactor_names,
                vec!["owned_rx".to_string()],
                "residual tracking must carry the reactor the guard refused to unload"
            );
        }

        // Once the subscriber unbinds, the retried unload must succeed and
        // drop tracking for good.
        scheduler
            .unload_graph(
                "subscriber_graph",
                crate::tenant_scope::TenantScope::tenant("public"),
            )
            .await
            .expect("subscriber graph should unbind");
        reconciler
            .unload_package(publisher_id)
            .await
            .expect("retried unload must succeed once subscribers are unbound");
        assert!(
            !reconciler
                .loaded_packages
                .read()
                .await
                .contains_key(&publisher_id),
            "tracking must be dropped after the successful retry"
        );

        scheduler.shutdown_all().await;
    }

    #[tokio::test]
    #[serial]
    async fn unload_package_succeeds_after_subscribers_unbound() {
        // Companion to the rejection test: once subscribers are unbound,
        // the publisher's unload completes cleanly and the reactor is
        // torn down.
        use crate::registry::reconciler::PackageState;
        use crate::registry::types::WorkflowPackageId;

        let endpoint_registry = EndpointRegistry::new();
        let scheduler = Arc::new(ComputationGraphScheduler::new(endpoint_registry));
        load_publishing_reactor_into_scheduler(&scheduler, "lone_rx", &["alpha"]).await;

        let reconciler = make_reconciler_with_scheduler(scheduler.clone());

        let publisher_id: WorkflowPackageId = uuid::Uuid::new_v4();
        reconciler.loaded_packages.write().await.insert(
            publisher_id,
            PackageState {
                metadata: WorkflowMetadata {
                    package_name: "publisher-lone".to_string(),
                    ..make_test_metadata()
                },
                task_namespaces: vec![],
                workflow_name: None,
                trigger_names: vec![],
                graph_name: None,
                reactor_names: vec!["lone_rx".to_string()],
                cron_schedule_ids: vec![],
                triggerless_graph_names: vec![],
            },
        );

        reconciler
            .unload_package(publisher_id)
            .await
            .expect("unload with no subscribers must succeed");

        assert!(
            scheduler
                .reactor_accumulator_names(
                    "lone_rx",
                    crate::tenant_scope::TenantScope::tenant("public")
                )
                .await
                .is_none(),
            "reactor must be torn down after publisher unload"
        );

        scheduler.shutdown_all().await;
    }

    /// CLOACINA-T-0564: `unload_package` must remove the reactor constructor from the
    /// Runtime registry, together with the teardown in the scheduler. If it
    /// does not, a reload of the same package leaves a stale constructor entry.
    /// A daemon that reloads the same package many times then collects dead entries.
    #[tokio::test]
    #[serial]
    async fn unload_package_drops_reactor_from_runtime_registry() {
        use crate::registry::reconciler::PackageState;
        use crate::registry::types::WorkflowPackageId;

        let endpoint_registry = EndpointRegistry::new();
        let scheduler = Arc::new(ComputationGraphScheduler::new(endpoint_registry));
        load_publishing_reactor_into_scheduler(&scheduler, "ephemeral_rx", &["alpha"]).await;

        let reconciler = make_reconciler_with_scheduler(scheduler.clone());

        // Mirror what the load path does for Rust packages: register the
        // reactor constructor in the Runtime registry. (For real loads
        // this happens via `view.reactors` projection in
        // `step_load_reactors`; here we register directly so the unload
        // arm has something to remove.)
        let runtime = runtime_of(&reconciler);
        runtime.register_reactor("ephemeral_rx".to_string(), || {
            cloacina_computation_graph::ReactorRegistration {
                name: "ephemeral_rx".to_string(),
                accumulator_names: vec!["alpha".to_string()],
                accumulator_specs: vec![],
                reaction_mode: cloacina_computation_graph::ReactionMode::WhenAny,
                criteria_accumulators: vec![],
                constructor: None,
            }
        });
        assert!(
            runtime.reactor_names().iter().any(|n| n == "ephemeral_rx"),
            "precondition: reactor constructor registered before unload"
        );

        let publisher_id: WorkflowPackageId = uuid::Uuid::new_v4();
        reconciler.loaded_packages.write().await.insert(
            publisher_id,
            PackageState {
                metadata: WorkflowMetadata {
                    package_name: "publisher-ephemeral".to_string(),
                    ..make_test_metadata()
                },
                task_namespaces: vec![],
                workflow_name: None,
                trigger_names: vec![],
                graph_name: None,
                reactor_names: vec!["ephemeral_rx".to_string()],
                cron_schedule_ids: vec![],
                triggerless_graph_names: vec![],
            },
        );

        reconciler
            .unload_package(publisher_id)
            .await
            .expect("unload should succeed when no subscribers are bound");

        assert!(
            !runtime.reactor_names().iter().any(|n| n == "ephemeral_rx"),
            "reactor constructor must be removed from Runtime registry after unload"
        );

        scheduler.shutdown_all().await;
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0918: partial-load schedule rollback + manifest input_strategy
    // -----------------------------------------------------------------------

    /// `rollback_schedule_rows` must delete each schedule id that a failed load
    /// made. `load_package` calls this cleanup on each inner failure. So a
    /// partial load cannot leave orphan cron or poll schedule rows.
    #[tokio::test]
    #[serial]
    async fn rollback_schedule_rows_unregisters_every_created_id() {
        let registrar = Arc::new(RecordingCronRegistrar::default());
        let reconciler = make_test_reconciler().with_cron_registrar(registrar.clone());
        let metadata = make_test_metadata();

        let created = vec!["schedule-1".to_string(), "schedule-2".to_string()];
        reconciler
            .rollback_schedule_rows(&metadata, &created, &std::collections::HashSet::new())
            .await;

        let unregisters = registrar.unregisters.lock().unwrap();
        assert_eq!(
            *unregisters,
            vec!["schedule-1".to_string(), "schedule-2".to_string()],
            "every schedule row created by the failed load must be dropped"
        );
    }

    /// A reconciler whose registrar writes schedule rows to a new SQLite
    /// database, as `DefaultRunner` sets it up.
    #[cfg(feature = "sqlite")]
    async fn make_reconciler_with_schedule_rows() -> (RegistryReconciler, crate::dal::DAL) {
        let url = format!(
            "file:reconciler_schedule_rows_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        );
        let db = crate::database::Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        let registrar = Arc::new(
            crate::runner::default_runner::cron_api::DalCronRegistrar::new(
                db.clone(),
                Arc::new(tokio::sync::Notify::new()),
            ),
        );
        let reconciler = make_test_reconciler().with_cron_registrar(registrar);
        runtime_of(&reconciler).register_trigger("nightly_cron".to_string(), || {
            Arc::new(MockCronTrigger {
                name: "nightly_cron".to_string(),
                workflow: "etl_workflow".to_string(),
                cron: "0 0 * * *".to_string(),
                timezone: None,
                catchup: None,
                max_active_runs: None,
            })
        });
        (reconciler, crate::dal::DAL::new(db))
    }

    /// CLOACINA-T-1057: a load that fails keeps a schedule row that existed
    /// before it, with its `last_run_at`. The register step of a new load of
    /// the package gives back the id of the existing row. The rollback of the
    /// failed load must not delete it.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    #[serial]
    async fn failed_load_keeps_a_schedule_row_that_existed_before_it() {
        let (reconciler, dal) = make_reconciler_with_schedule_rows().await;
        let metadata = make_test_metadata();
        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("cron-pkg", &pre_r, &pre_t, &pre_g, &[]);

        // An earlier good load made the row, and the schedule has run: its
        // last fire was two days ago and the next one was due a day ago.
        let first_load = reconciler
            .step_load_cron_triggers(&metadata, &view)
            .await
            .expect("first load registers the schedule");
        assert_eq!(first_load.len(), 1);
        let schedule_id: crate::database::universal_types::UniversalUuid =
            first_load[0].parse::<Uuid>().unwrap().into();
        let last_run = chrono::Utc::now() - chrono::Duration::days(2);
        let due = chrono::Utc::now() - chrono::Duration::days(1);
        dal.schedule()
            .update_schedule_times(schedule_id, last_run, due)
            .await
            .unwrap();

        // The next load registers the same schedule, then a later step
        // fails: the steps of `load_package` around `load_package_inner`.
        let existing = reconciler
            .schedule_ids_before_load(&metadata)
            .await
            .expect("the existing rows are read");
        let reloaded = reconciler
            .step_load_cron_triggers(&metadata, &view)
            .await
            .expect("the re-load registers the schedule");
        assert_eq!(reloaded, first_load, "the re-load finds the existing row");
        reconciler
            .rollback_schedule_rows(&metadata, &reloaded, &existing)
            .await;

        let rows = dal.schedule().list(None, false, 100, 0).await.unwrap();
        let row = rows
            .iter()
            .find(|s| s.id == schedule_id)
            .expect("a failed load must keep the schedule row that existed before it");
        assert_eq!(
            row.last_run_at.map(|t| t.0.timestamp()),
            Some(last_run.timestamp()),
            "a failed load must keep last_run_at"
        );
        assert_eq!(
            row.next_run_at.map(|t| t.0.timestamp()),
            Some(due.timestamp()),
            "a failed load must keep next_run_at, so the missed fire stays due"
        );
    }

    /// A task that counts its runs, for the workflow of the cron trigger of
    /// [`make_test_metadata`].
    #[cfg(feature = "sqlite")]
    struct CountedTask(Arc<std::sync::atomic::AtomicUsize>);

    #[cfg(feature = "sqlite")]
    #[async_trait::async_trait]
    impl crate::Task for CountedTask {
        async fn execute(
            &self,
            context: crate::Context<serde_json::Value>,
        ) -> Result<crate::Context<serde_json::Value>, crate::TaskError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(context)
        }

        fn id(&self) -> &str {
            "work"
        }

        fn dependencies(&self) -> &[crate::TaskNamespace] {
            &[]
        }
    }

    /// CLOACINA-T-1057: the missed fire runs after the next good load. The
    /// test has a schedule with a due fire, and a load that fails (its register
    /// step, then the rollback). No fire occurs while the workflow is not in
    /// the runtime. Then a good load gives one run, for the due fire (`skip`,
    /// the default policy).
    #[cfg(feature = "sqlite")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial]
    async fn missed_fire_runs_after_the_next_good_load() {
        use crate::runner::{DefaultRunner, DefaultRunnerConfig};

        let dir = tempfile::tempdir().expect("temp dir");
        let url = format!("sqlite://{}", dir.path().join("t1057.db").display());
        let reconciler = make_test_reconciler();
        let runtime = runtime_of(&reconciler);
        runtime.register_trigger("nightly_cron".to_string(), || {
            Arc::new(MockCronTrigger {
                name: "nightly_cron".to_string(),
                workflow: "etl_workflow".to_string(),
                cron: "0 0 * * *".to_string(),
                timezone: None,
                catchup: None,
                max_active_runs: None,
            })
        });
        let config = DefaultRunnerConfig::builder()
            .enable_cron_scheduling(true)
            .cron_poll_interval(std::time::Duration::from_millis(200))
            .cron_enable_recovery(false)
            .enable_trigger_scheduling(false)
            .enable_registry_reconciler(false)
            .build()
            .expect("runner config");
        let runner = DefaultRunner::builder()
            .database_url(&url)
            .with_config(config)
            .runtime_arc(runtime.clone())
            .build()
            .await
            .expect("runner");
        let reconciler = reconciler.with_cron_registrar(Arc::new(
            crate::runner::default_runner::cron_api::DalCronRegistrar::new(
                runner.database().clone(),
                Arc::new(tokio::sync::Notify::new()),
            ),
        ));
        let dal = crate::dal::DAL::new(runner.database().clone());
        let metadata = make_test_metadata();
        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("cron-pkg", &pre_r, &pre_t, &pre_g, &[]);

        // An earlier good load made the row; its next fire was due a day ago.
        let first_load = reconciler
            .step_load_cron_triggers(&metadata, &view)
            .await
            .expect("first load registers the schedule");
        let schedule_id: crate::database::universal_types::UniversalUuid =
            first_load[0].parse::<Uuid>().unwrap().into();
        let last_run = chrono::Utc::now() - chrono::Duration::days(2);
        let due = chrono::Utc::now() - chrono::Duration::days(1);
        dal.schedule()
            .update_schedule_times(schedule_id, last_run, due)
            .await
            .unwrap();

        // A load that fails after its register step.
        let existing = reconciler
            .schedule_ids_before_load(&metadata)
            .await
            .expect("the existing rows are read");
        let reloaded = reconciler
            .step_load_cron_triggers(&metadata, &view)
            .await
            .expect("the re-load registers the schedule");
        reconciler
            .rollback_schedule_rows(&metadata, &reloaded, &existing)
            .await;
        runner.notify_cron_change();
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let fires = dal
            .schedule_execution()
            .list_by_schedule(schedule_id, 100, 0)
            .await
            .expect("fires");
        assert!(
            fires.is_empty(),
            "no fire while the workflow is not in the runtime"
        );

        // The next good load: the schedule is registered again and the
        // workflow is in the runtime.
        reconciler
            .step_load_cron_triggers(&metadata, &view)
            .await
            .expect("the good load registers the schedule");
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let task: Arc<dyn crate::Task> = Arc::new(CountedTask(runs.clone()));
        let workflow = crate::Workflow::builder("etl_workflow")
            .add_task(task.clone())
            .expect("add task")
            .build()
            .expect("build workflow");
        let namespace = crate::TaskNamespace::new(
            workflow.tenant(),
            workflow.package(),
            workflow.name(),
            "work",
        );
        runtime.register_task(namespace, move || task.clone());
        runtime.register_workflow("etl_workflow".to_string(), move || workflow.clone());
        runner.notify_cron_change();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while runs.load(std::sync::atomic::Ordering::SeqCst) == 0
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let fires = dal
            .schedule_execution()
            .list_by_schedule(schedule_id, 100, 0)
            .await
            .expect("fires");
        let run_count = runs.load(std::sync::atomic::Ordering::SeqCst);
        runner.shutdown().await.expect("shutdown");

        assert_eq!(run_count, 1, "`skip`: one run for the missed fire");
        assert_eq!(fires.len(), 1);
        assert_eq!(
            fires[0].scheduled_time.map(|t| t.0.timestamp()),
            Some(due.timestamp()),
            "the run is for the fire that was due"
        );
    }

    /// With the real registrar, the rollback still deletes a row that the
    /// failed load made (CLOACINA-T-0918).
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    #[serial]
    async fn failed_load_rolls_back_a_schedule_row_it_made() {
        let (reconciler, dal) = make_reconciler_with_schedule_rows().await;
        let metadata = make_test_metadata();
        let (pre_r, pre_t, pre_g) = empty_pre_snapshots();
        let view = reconciler.build_view_python("cron-pkg", &pre_r, &pre_t, &pre_g, &[]);

        let existing = reconciler
            .schedule_ids_before_load(&metadata)
            .await
            .expect("the existing rows are read");
        assert!(existing.is_empty(), "no schedule row before the first load");
        let created = reconciler
            .step_load_cron_triggers(&metadata, &view)
            .await
            .expect("the load registers the schedule");
        assert_eq!(created.len(), 1);
        reconciler
            .rollback_schedule_rows(&metadata, &created, &existing)
            .await;

        let rows = dal.schedule().list(None, false, 100, 0).await.unwrap();
        assert!(
            rows.is_empty(),
            "a failed load must remove the schedule row it made"
        );
    }

    /// When an operator removes a package, its schedules go too:
    /// `unload_package` deletes each schedule id that the package holds.
    #[tokio::test]
    #[serial]
    async fn unload_package_removes_the_schedules_of_the_package() {
        let registrar = Arc::new(RecordingCronRegistrar::default());
        let reconciler = make_test_reconciler().with_cron_registrar(registrar.clone());
        let package_id: WorkflowPackageId = uuid::Uuid::new_v4();
        reconciler.loaded_packages.write().await.insert(
            package_id,
            PackageState {
                metadata: make_test_metadata(),
                task_namespaces: vec![],
                workflow_name: None,
                trigger_names: vec![],
                graph_name: None,
                reactor_names: vec![],
                cron_schedule_ids: vec!["schedule-1".to_string(), "schedule-2".to_string()],
                triggerless_graph_names: vec![],
            },
        );

        reconciler
            .unload_package(package_id)
            .await
            .expect("unload should succeed");

        assert_eq!(
            *registrar.unregisters.lock().unwrap(),
            vec!["schedule-1".to_string(), "schedule-2".to_string()],
            "an unload must remove every schedule of the package"
        );
    }

    /// CLOACINA-T-0918: the `[metadata] input_strategy` of the manifest must reach
    /// the declaration of the scheduler. The `package!()` FFI shell always
    /// gives the wire default ("latest"). `step_load_reactor_bound_cgs` overrides
    /// it from the manifest before it makes the declaration.
    #[tokio::test]
    #[serial]
    async fn manifest_input_strategy_overrides_ffi_wire_default() {
        use cloacina_workflow_plugin::{GraphPackageMetadata, types::AccumulatorDeclarationEntry};

        let endpoint_registry = EndpointRegistry::new();
        let scheduler = Arc::new(ComputationGraphScheduler::new(endpoint_registry));
        let reconciler = make_reconciler_with_scheduler(scheduler.clone());

        let metadata = WorkflowMetadata {
            package_name: "sequential-pkg".to_string(),
            ..make_test_metadata()
        };
        // Bundled-form graph (no trigger_reactor) — skips cross-package
        // validation and spins its own reactor inside `load_graph`.
        let view = PackageLoadView {
            triggers: vec![],
            reactors: vec![],
            graph: Some(GraphPackageMetadata {
                graph_name: "sequential_graph".to_string(),
                package_name: "sequential-pkg".to_string(),
                reaction_mode: "when_any".to_string(),
                // What the FFI shell always reports (the wire default).
                input_strategy: "latest".to_string(),
                accumulators: vec![AccumulatorDeclarationEntry {
                    name: "src".to_string(),
                    accumulator_type: "passthrough".to_string(),
                    config: Default::default(),
                }],
                trigger_reactor: None,
                graph_data_json: None,
            }),
        };
        let manifest = cloacina_workflow_plugin::CloacinaMetadata {
            input_strategy: Some("sequential".to_string()),
            ..make_cloacina_metadata()
        };

        reconciler
            .step_load_reactor_bound_cgs(&metadata, &view, &manifest, no_code, None)
            .await
            .expect("bundled-form graph load should succeed");

        let graphs = scheduler.list_graphs().await;
        let status = graphs
            .iter()
            .find(|g| g.name == "sequential_graph")
            .expect("graph must be loaded into the scheduler");
        assert_eq!(
            status.input_strategy, "sequential",
            "manifest input_strategy must override the FFI wire default"
        );

        scheduler.shutdown_all().await;
    }

    /// CLOACINA-T-1135: the input strategy of the manifest applies to the graph
    /// and to the reactor of the same package that the graph binds to. So the
    /// graph loads with it.
    #[tokio::test]
    #[serial]
    async fn the_manifest_strategy_applies_to_the_graphs_own_reactor() {
        use cloacina_workflow_plugin::{
            GraphPackageMetadata, ReactorPackageMetadata, types::AccumulatorDeclarationEntry,
        };
        let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
        let reconciler = make_reconciler_with_scheduler(scheduler.clone());
        let metadata = WorkflowMetadata {
            package_name: "own-rx".to_string(),
            ..make_test_metadata()
        };
        let accumulator = AccumulatorDeclarationEntry {
            name: "alpha".to_string(),
            accumulator_type: "passthrough".to_string(),
            config: Default::default(),
        };
        let view = PackageLoadView {
            triggers: vec![],
            reactors: vec![ReactorPackageMetadata {
                name: "own_rx".to_string(),
                package_name: "own-rx".to_string(),
                reaction_mode: "when_any".to_string(),
                accumulators: vec![accumulator.clone()],
                criteria_accumulators: vec![],
                member: None,
            }],
            graph: Some(GraphPackageMetadata {
                graph_name: "own_graph".to_string(),
                package_name: "own-rx".to_string(),
                reaction_mode: "when_any".to_string(),
                input_strategy: "latest".to_string(),
                accumulators: vec![accumulator],
                trigger_reactor: Some("own_rx".to_string()),
                graph_data_json: None,
            }),
        };
        let manifest = cloacina_workflow_plugin::CloacinaMetadata {
            input_strategy: Some("sequential".to_string()),
            ..make_cloacina_metadata()
        };

        reconciler
            .step_load_reactors(&metadata, &view, &manifest, None)
            .await
            .expect("the reactor loads");
        reconciler
            .step_load_reactor_bound_cgs(&metadata, &view, &manifest, no_code, None)
            .await
            .expect("the graph loads on its own reactor");

        let graphs = scheduler.list_graphs().await;
        let status = graphs
            .iter()
            .find(|g| g.name == "own_graph")
            .expect("the graph is loaded");
        assert_eq!(status.reactor.as_deref(), Some("own_rx"));
        assert_eq!(status.input_strategy, "sequential");
        scheduler.shutdown_all().await;
    }

    /// CLOACINA-T-1135: a graph that binds to a reactor of a different package
    /// with a different input strategy fails the load, with a reason. The
    /// runtime does not keep the graph.
    #[tokio::test]
    #[serial]
    async fn a_graph_with_another_strategy_than_a_shared_reactor_fails_the_load() {
        let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
        load_publishing_reactor_into_scheduler(&scheduler, "shared_rx", &["alpha"]).await;
        let reconciler = make_reconciler_with_scheduler(scheduler.clone());
        let metadata = WorkflowMetadata {
            package_name: "subscriber-sequential".to_string(),
            ..make_test_metadata()
        };
        let view = make_test_view_with_subscriber_graph(
            "subscriber-sequential",
            "shared_rx",
            vec!["alpha"],
        );
        let manifest = cloacina_workflow_plugin::CloacinaMetadata {
            input_strategy: Some("sequential".to_string()),
            ..make_cloacina_metadata()
        };

        let err = reconciler
            .step_load_reactor_bound_cgs(&metadata, &view, &manifest, no_code, None)
            .await
            .expect_err("a different contract fails the load");
        let msg = err.to_string();
        assert!(msg.contains("subscriber-sequential_graph"), "{msg}");
        assert!(msg.contains("shared_rx"), "{msg}");
        assert!(msg.contains("input strategy differs"), "{msg}");
        assert!(
            reconciler
                .runtime
                .as_ref()
                .unwrap()
                .get_computation_graph("subscriber-sequential_graph")
                .is_none()
        );
        assert!(scheduler.list_graphs().await.is_empty());
        scheduler.shutdown_all().await;
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1153: each computation graph load error fails the package
    // load; the version is refused with the reason on its row.
    // -----------------------------------------------------------------------
    mod graph_load_refusal {
        use super::placement_check::RefusalRecorder;
        use super::*;
        use cloacina_workflow_plugin::{
            GraphPackageMetadata, ReactorPackageMetadata, types::AccumulatorDeclarationEntry,
        };

        fn refusing_reconciler(
            scheduler: Arc<ComputationGraphScheduler>,
        ) -> (RegistryReconciler, Arc<RefusalRecorder>) {
            let registry = Arc::new(RefusalRecorder::default());
            let (_tx, rx) = tokio::sync::watch::channel(false);
            let reconciler =
                RegistryReconciler::new(registry.clone(), ReconcilerConfig::default(), rx)
                    .expect("create reconciler")
                    .with_runtime(Arc::new(Runtime::empty()))
                    .with_graph_scheduler(scheduler);
            (reconciler, registry)
        }

        fn passthrough(name: &str) -> AccumulatorDeclarationEntry {
            AccumulatorDeclarationEntry {
                name: name.to_string(),
                accumulator_type: "passthrough".to_string(),
                config: Default::default(),
            }
        }

        /// Returns a package view with the reactor `rx` (of `alpha`) and a graph that binds to it.
        fn graph_view(graph: &str) -> PackageLoadView {
            PackageLoadView {
                triggers: vec![],
                reactors: vec![ReactorPackageMetadata {
                    name: "rx".to_string(),
                    package_name: "test-pkg".to_string(),
                    reaction_mode: "when_any".to_string(),
                    accumulators: vec![passthrough("alpha")],
                    criteria_accumulators: vec![],
                    member: None,
                }],
                graph: Some(GraphPackageMetadata {
                    graph_name: graph.to_string(),
                    package_name: "test-pkg".to_string(),
                    reaction_mode: "when_any".to_string(),
                    input_strategy: "latest".to_string(),
                    accumulators: vec![passthrough("alpha")],
                    trigger_reactor: Some("rx".to_string()),
                    graph_data_json: None,
                }),
            }
        }

        /// Returns the one recorded refusal: its package and its reason.
        fn refusal(registry: &RefusalRecorder) -> (WorkflowPackageId, String) {
            let refused = registry.refused.lock().unwrap();
            assert_eq!(refused.len(), 1, "{refused:?}");
            refused[0].clone()
        }

        /// A graph library that does not open refuses the package. Before,
        /// the graph loaded and failed at each fire. The reconciler unloads the
        /// reactor of the refused package.
        #[tokio::test]
        #[serial]
        async fn a_graph_library_that_does_not_open_refuses_the_package() {
            let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
            let (reconciler, registry) = refusing_reconciler(scheduler.clone());
            let metadata = make_test_metadata();
            let view = graph_view("broken_graph");
            let manifest = make_cloacina_metadata();

            reconciler
                .step_load_reactors(&metadata, &view, &manifest, None)
                .await
                .expect("the reactor loads");
            let err = reconciler
                .step_load_reactor_bound_cgs(
                    &metadata,
                    &view,
                    &manifest,
                    from_library(b"not a library"),
                    None,
                )
                .await
                .expect_err("a graph library that does not open fails the load");
            let message = err.to_string();
            assert!(
                message.contains("package test-pkg v1.0.0 is refused"),
                "{message}"
            );
            assert!(
                message.contains("computation graph 'broken_graph' cannot be opened"),
                "{message}"
            );

            let (id, reason) = refusal(&registry);
            assert_eq!(id, metadata.id);
            assert!(reason.contains("'broken_graph'"), "{reason}");
            assert!(scheduler.list_graphs().await.is_empty());
            assert!(
                scheduler.list_reactors().await.is_empty(),
                "the refused package's reactor is unloaded"
            );
            assert!(
                runtime_of(&reconciler)
                    .get_computation_graph("broken_graph")
                    .is_none()
            );
            scheduler.shutdown_all().await;
        }

        /// The scheduler refuses the graph (here: it holds a graph of that name
        /// already). Before, the package loaded without its graph.
        #[tokio::test]
        #[serial]
        async fn a_graph_the_scheduler_refuses_refuses_the_package() {
            let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
            let (first, _) = refusing_reconciler(scheduler.clone());
            let manifest = make_cloacina_metadata();
            let mut view = graph_view("taken_graph");
            view.reactors.clear();
            view.graph.as_mut().unwrap().trigger_reactor = None;
            first
                .step_load_reactor_bound_cgs(&make_test_metadata(), &view, &manifest, no_code, None)
                .await
                .expect("the first graph loads");

            let (reconciler, registry) = refusing_reconciler(scheduler.clone());
            let metadata = WorkflowMetadata {
                id: Uuid::new_v4(),
                package_name: "second-pkg".to_string(),
                ..make_test_metadata()
            };
            let err = reconciler
                .step_load_reactor_bound_cgs(&metadata, &view, &manifest, no_code, None)
                .await
                .expect_err("a graph the scheduler refuses fails the load");
            let message = err.to_string();
            assert!(
                message.contains("package second-pkg v1.0.0 is refused"),
                "{message}"
            );
            assert!(
                message.contains("computation graph 'taken_graph' cannot be loaded"),
                "{message}"
            );
            assert!(message.contains("already loaded"), "{message}");
            assert_eq!(refusal(&registry).0, metadata.id);
            assert!(
                runtime_of(&reconciler)
                    .get_computation_graph("taken_graph")
                    .is_none()
            );
            scheduler.shutdown_all().await;
        }

        /// A reactor that cannot load (here: one of that name runs with different
        /// accumulators) refuses the package. Before, it was a warning.
        #[tokio::test]
        #[serial]
        async fn a_reactor_that_does_not_load_refuses_the_package() {
            let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
            load_publishing_reactor_into_scheduler(&scheduler, "rx", &["beta"]).await;
            let (reconciler, registry) = refusing_reconciler(scheduler.clone());
            let metadata = make_test_metadata();

            let err = reconciler
                .step_load_reactors(&metadata, &graph_view("g"), &make_cloacina_metadata(), None)
                .await
                .expect_err("a reactor that does not load fails the load");
            let message = err.to_string();
            assert!(
                message.contains("package test-pkg v1.0.0 is refused"),
                "{message}"
            );
            assert!(
                message.contains("its reactors cannot be loaded"),
                "{message}"
            );
            assert!(message.contains("'rx'"), "{message}");
            assert_eq!(refusal(&registry).0, metadata.id);
            scheduler.shutdown_all().await;
        }

        /// CLOACINA-T-1235: a reactor accumulator of an unknown type refuses
        /// the package, and the error lists the types. Before, a passthrough
        /// accumulator ran in its place.
        #[tokio::test]
        #[serial]
        async fn an_unknown_accumulator_type_of_a_reactor_refuses_the_package() {
            let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
            let (reconciler, registry) = refusing_reconciler(scheduler.clone());
            let metadata = make_test_metadata();
            let mut view = graph_view("g");
            view.reactors[0].accumulators[0].accumulator_type = "steam".to_string();

            let err = reconciler
                .step_load_reactors(&metadata, &view, &make_cloacina_metadata(), None)
                .await
                .expect_err("an unknown accumulator type fails the load");
            let message = err.to_string();
            assert!(message.contains("accumulator 'alpha'"), "{message}");
            assert!(message.contains("'steam'"), "{message}");
            assert!(
                message.contains("passthrough, stream, state, batch, polling"),
                "{message}"
            );
            assert_eq!(refusal(&registry).0, metadata.id);
            assert!(scheduler.list_reactors().await.is_empty());
            scheduler.shutdown_all().await;
        }

        /// CLOACINA-T-1235: the same for an accumulator of the graph.
        #[tokio::test]
        #[serial]
        async fn an_unknown_accumulator_type_of_a_graph_refuses_the_package() {
            let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
            let (reconciler, registry) = refusing_reconciler(scheduler.clone());
            let metadata = make_test_metadata();
            let mut view = graph_view("steam_graph");
            view.reactors.clear();
            let graph = view.graph.as_mut().unwrap();
            graph.trigger_reactor = None;
            graph.accumulators[0].accumulator_type = "steam".to_string();

            let err = reconciler
                .step_load_reactor_bound_cgs(
                    &metadata,
                    &view,
                    &make_cloacina_metadata(),
                    no_code,
                    None,
                )
                .await
                .expect_err("an unknown accumulator type fails the load");
            let message = err.to_string();
            assert!(message.contains("'steam'"), "{message}");
            assert!(
                message.contains("passthrough, stream, state, batch, polling"),
                "{message}"
            );
            assert_eq!(refusal(&registry).0, metadata.id);
            assert!(scheduler.list_graphs().await.is_empty());
            scheduler.shutdown_all().await;
        }

        /// A library whose trigger-less graphs the reconciler cannot read
        /// refuses the package. Before, it read as "no trigger-less graph".
        #[tokio::test]
        #[serial]
        async fn trigger_less_graphs_that_cannot_be_read_refuse_the_package() {
            let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
            let (reconciler, registry) = refusing_reconciler(scheduler.clone());
            let metadata = make_test_metadata();
            let view = PackageLoadView {
                triggers: vec![],
                reactors: vec![],
                graph: None,
            };

            let err = reconciler
                .step_load_triggerless_cgs(&metadata, &view, Some(&b"not a library"[..]))
                .await
                .expect_err("an unreadable library fails the load");
            let message = err.to_string();
            assert!(
                message.contains("package test-pkg v1.0.0 is refused"),
                "{message}"
            );
            assert!(
                message.contains("trigger-less computation graphs cannot be read"),
                "{message}"
            );
            assert_eq!(refusal(&registry).0, metadata.id);
            scheduler.shutdown_all().await;
        }

        /// A subscriber whose accumulator is outside the contract of its
        /// upstream reactor refuses the version (CLOACINA-T-1262). Before, the
        /// load failed, and each pass tried it again.
        #[tokio::test]
        #[serial]
        async fn a_subscriber_outside_its_upstreams_contract_refuses_the_package() {
            let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
            load_publishing_reactor_into_scheduler(&scheduler, "shared_rx", &["alpha", "beta"])
                .await;
            let (reconciler, registry) = refusing_reconciler(scheduler.clone());
            let metadata = WorkflowMetadata {
                package_name: "subscriber-mismatched".to_string(),
                ..make_test_metadata()
            };
            let view = make_test_view_with_subscriber_graph(
                "subscriber-mismatched",
                "shared_rx",
                vec!["alpha", "gamma"],
            );

            let err = reconciler
                .step_load_reactor_bound_cgs(
                    &metadata,
                    &view,
                    &make_cloacina_metadata(),
                    no_code,
                    None,
                )
                .await
                .expect_err("an accumulator outside the contract fails the load");
            let message = err.to_string();
            assert!(
                message.contains("package subscriber-mismatched v1.0.0 is refused"),
                "{message}"
            );
            let (id, reason) = refusal(&registry);
            assert_eq!(id, metadata.id);
            assert!(reason.contains("'shared_rx'"), "{reason}");
            assert!(reason.contains("\"gamma\""), "{reason}");
            assert!(
                runtime_of(&reconciler)
                    .get_computation_graph("subscriber-mismatched_graph")
                    .is_none()
            );
            assert_eq!(
                scheduler.list_reactors().await.len(),
                1,
                "the publisher's reactor keeps running"
            );
            scheduler.shutdown_all().await;
        }

        /// When the publisher of a subscriber has not loaded yet, the load of
        /// the subscriber fails, but the reconciler does not refuse it. After
        /// the publisher loads, the subscriber loads (CLOACINA-T-1262).
        #[tokio::test]
        #[serial]
        async fn a_subscriber_before_its_publisher_is_not_refused_and_loads_later() {
            let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
            let (reconciler, registry) = refusing_reconciler(scheduler.clone());
            let metadata = WorkflowMetadata {
                package_name: "subscriber-early".to_string(),
                ..make_test_metadata()
            };
            let view =
                make_test_view_with_subscriber_graph("subscriber-early", "late_rx", vec!["alpha"]);
            let manifest = make_cloacina_metadata();

            let err = reconciler
                .step_load_reactor_bound_cgs(&metadata, &view, &manifest, no_code, None)
                .await
                .expect_err("no publisher yet fails the load");
            assert!(
                err.to_string()
                    .contains("the publishing package must load before"),
                "{err}"
            );
            assert!(
                registry.refused.lock().unwrap().is_empty(),
                "a missing publisher does not refuse the version"
            );

            load_publishing_reactor_into_scheduler(&scheduler, "late_rx", &["alpha"]).await;
            reconciler
                .step_load_reactor_bound_cgs(&metadata, &view, &manifest, no_code, None)
                .await
                .expect("the subscriber loads once its publisher is loaded");
            assert!(registry.refused.lock().unwrap().is_empty());
            assert!(
                scheduler
                    .list_graphs()
                    .await
                    .iter()
                    .any(|g| g.name == "subscriber-early_graph"),
                "the subscriber's graph runs"
            );
            scheduler.shutdown_all().await;
        }
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0836 / CLOACINA-T-0832: Step 5b — packaged constructor-node resolution
    // against bundled providers. Gated on `constructors-wasm` (wasmtime); builds
    // the packaged consumer fixture cdylib + the provider wasm archive in-test.
    // -----------------------------------------------------------------------
    #[cfg(feature = "constructors-wasm")]
    mod constructor_nodes {
        use super::*;
        use crate::registry::WorkflowRegistry;
        use crate::registry::types::LoadedWorkflow;
        use async_trait::async_trait;
        use std::path::PathBuf;
        use std::sync::OnceLock;

        fn workspace_root() -> PathBuf {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
        }

        /// Builds the packaged consumer fixture once and returns its bytes. It
        /// is a cdylib whose `constructor!` node becomes a ConstructorEntry declaration.
        fn consumer_cdylib() -> &'static [u8] {
            static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
            BYTES.get_or_init(|| {
                let root = workspace_root().canonicalize().unwrap();
                let fixture = root.join("examples/constructor-contract/packaged-consumer-fixture");

                // Stage a temp copy with `__WORKSPACE__` rewritten to the absolute
                // workspace root (same template scheme as compiler-happy-rust).
                let stage = tempfile::TempDir::new().unwrap().keep();
                std::fs::create_dir_all(stage.join("src")).unwrap();
                let cargo = std::fs::read_to_string(fixture.join("Cargo.toml"))
                    .unwrap()
                    .replace("__WORKSPACE__", &root.display().to_string());
                std::fs::write(stage.join("Cargo.toml"), cargo).unwrap();
                for f in ["build.rs", "package.toml"] {
                    std::fs::copy(fixture.join(f), stage.join(f)).unwrap();
                }
                std::fs::copy(fixture.join("src/lib.rs"), stage.join("src/lib.rs")).unwrap();

                // The inner build gets its own target folder, so a
                // `CARGO_TARGET_DIR` set for the outer build does not move the
                // library away from where it is read.
                let target_dir = stage.join("target");
                let status = std::process::Command::new("cargo")
                    .args(["build", "--lib", "--target-dir"])
                    .arg(&target_dir)
                    .env_remove("CARGO_TARGET_DIR")
                    .current_dir(&stage)
                    .status()
                    .expect("spawn cargo build for packaged-consumer-fixture");
                assert!(status.success(), "packaged-consumer-fixture build failed");

                let ext = if cfg!(target_os = "macos") {
                    "dylib"
                } else {
                    "so"
                };
                std::fs::read(
                    target_dir
                        .join("debug")
                        .join(format!("libpackaged_consumer_fixture.{ext}")),
                )
                .expect("read built consumer cdylib")
            })
        }

        /// Builds and packs the `cloacina-provider-fs` provider archive once.
        /// The compiler stores the same archive in `package_providers`.
        fn provider_archive() -> &'static [u8] {
            static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
            BYTES.get_or_init(|| {
                let out = tempfile::TempDir::new().unwrap().keep();
                let archive = out.join("cloacina-provider-fs.cloacina");
                let opts = crate::packaging::constructor_provider::ProviderPackageOptions {
                    crate_dir: workspace_root().join("providers/cloacina-provider-fs"),
                    output: Some(archive.clone()),
                    sign_key: None,
                    manifest_bin: "emit_manifest".to_string(),
                    release: false,
                    runtime: cloacina_constructor_contract::ProviderRuntime::Wasm,
                };
                crate::packaging::constructor_provider::package_constructor_provider(&opts)
                    .expect("package cloacina-provider-fs");
                std::fs::read(&archive).expect("read provider archive")
            })
        }

        /// A registry stub whose only real behavior is to return the provider
        /// archives of the package. `step_load_constructor_nodes` reads them.
        struct ProviderStubRegistry {
            providers: Vec<(String, Vec<u8>)>,
        }

        #[async_trait]
        impl WorkflowRegistry for ProviderStubRegistry {
            async fn register_workflow(
                &mut self,
                _package_data: Vec<u8>,
            ) -> Result<WorkflowPackageId, RegistryError> {
                unimplemented!("stub")
            }
            async fn get_workflow(
                &self,
                _package_name: &str,
                _version: &str,
            ) -> Result<Option<LoadedWorkflow>, RegistryError> {
                Ok(None)
            }
            async fn list_workflows(&self) -> Result<Vec<WorkflowMetadata>, RegistryError> {
                Ok(vec![])
            }
            async fn unregister_workflow(
                &mut self,
                _package_name: &str,
                _version: &str,
            ) -> Result<(), RegistryError> {
                Ok(())
            }
            async fn get_package_providers(
                &self,
                _package_name: &str,
                _version: &str,
            ) -> Result<Vec<(String, Vec<u8>)>, RegistryError> {
                Ok(self.providers.clone())
            }
        }

        fn make_reconciler_with_providers(providers: Vec<(String, Vec<u8>)>) -> RegistryReconciler {
            let registry = Arc::new(ProviderStubRegistry { providers });
            let config = ReconcilerConfig::default();
            let (_tx, rx) = tokio::sync::watch::channel(false);
            RegistryReconciler::new(registry, config, rx)
                .expect("create reconciler")
                .with_runtime(Arc::new(Runtime::empty()))
        }

        fn consumer_metadata() -> WorkflowMetadata {
            WorkflowMetadata {
                package_name: "packaged-consumer-fixture".to_string(),
                version: "0.1.0".to_string(),
                workflow_name: "provider_consumer".to_string(),
                ..make_test_metadata()
            }
        }

        // -------------------------------------------------------------------
        // CLOACINA-T-1292: a packaged trigger and reactor that provider
        // members run (`examples/constructor-contract/packaged-member-fixture`).
        // -------------------------------------------------------------------

        /// Builds the packaged member fixture once, and returns the path of the library.
        fn member_cdylib_path() -> &'static PathBuf {
            static PATH: OnceLock<PathBuf> = OnceLock::new();
            PATH.get_or_init(|| {
                let root = workspace_root().canonicalize().unwrap();
                let fixture = root.join("examples/constructor-contract/packaged-member-fixture");
                let stage = tempfile::TempDir::new().unwrap().keep();
                std::fs::create_dir_all(stage.join("src")).unwrap();
                let cargo = std::fs::read_to_string(fixture.join("Cargo.toml"))
                    .unwrap()
                    .replace("__WORKSPACE__", &root.display().to_string());
                std::fs::write(stage.join("Cargo.toml"), cargo).unwrap();
                for f in ["build.rs", "package.toml"] {
                    std::fs::copy(fixture.join(f), stage.join(f)).unwrap();
                }
                std::fs::copy(fixture.join("src/lib.rs"), stage.join("src/lib.rs")).unwrap();
                let target_dir = stage.join("target");
                let status = std::process::Command::new("cargo")
                    .args(["build", "--lib", "--target-dir"])
                    .arg(&target_dir)
                    .env_remove("CARGO_TARGET_DIR")
                    .current_dir(&stage)
                    .status()
                    .expect("spawn cargo build for packaged-member-fixture");
                assert!(status.success(), "packaged-member-fixture build failed");
                let ext = if cfg!(target_os = "macos") {
                    "dylib"
                } else {
                    "so"
                };
                target_dir
                    .join("debug")
                    .join(format!("libpackaged_member_fixture.{ext}"))
            })
        }

        /// The sensor and quorum provider archives, built and packed once.
        fn member_providers() -> Vec<(String, Vec<u8>)> {
            static ARCHIVES: OnceLock<Vec<(String, Vec<u8>)>> = OnceLock::new();
            ARCHIVES
                .get_or_init(|| {
                    ["cloacina-provider-sensor", "cloacina-provider-quorum"]
                        .iter()
                        .map(|name| {
                            let out = tempfile::TempDir::new().unwrap().keep();
                            let archive = out.join(format!("{name}.cloacina"));
                            let opts =
                                crate::packaging::constructor_provider::ProviderPackageOptions {
                                    crate_dir: workspace_root()
                                        .join("examples/constructor-contract")
                                        .join(name),
                                    output: Some(archive.clone()),
                                    sign_key: None,
                                    manifest_bin: "emit_manifest".to_string(),
                                    release: false,
                                    runtime: cloacina_constructor_contract::ProviderRuntime::Wasm,
                                };
                            crate::packaging::constructor_provider::package_constructor_provider(
                                &opts,
                            )
                            .unwrap_or_else(|e| panic!("package {name}: {e}"));
                            (name.to_string(), std::fs::read(&archive).unwrap())
                        })
                        .collect()
                })
                .clone()
        }

        fn member_metadata() -> WorkflowMetadata {
            WorkflowMetadata {
                package_name: "packaged-member-fixture".to_string(),
                version: "0.1.0".to_string(),
                workflow_name: "member_consumer".to_string(),
                ..make_test_metadata()
            }
        }

        fn member_fixture_handle() -> fidius_host::PluginHandle {
            let bytes = std::fs::read(member_cdylib_path()).expect("read member fixture");
            load_plugin_handle_from_bytes(&bytes).expect("open member fixture")
        }

        /// The packaged library holds the reference of each member: the
        /// `from`, `constructor`, `config` and `grants` of the trigger and of the reactor.
        #[tokio::test]
        #[serial]
        async fn a_packaged_trigger_and_reactor_carry_their_member_references() {
            let handle = member_fixture_handle();
            let triggers =
                crate::computation_graph::packaging_bridge::call_get_trigger_metadata(&handle)
                    .unwrap();
            let trigger = triggers
                .iter()
                .find(|t| t.name == "FixtureReady")
                .expect("the trigger is declared");
            assert_eq!(trigger.workflow_name, "member_consumer");
            assert_eq!(trigger.poll_interval, "1000ms");
            let member = trigger.member.as_ref().expect("the trigger names a member");
            assert_eq!(member.from, "cloacina-provider-sensor@0.1.0");
            assert_eq!(member.constructor, "file_present");
            assert_eq!(
                member.config,
                vec![(
                    "path".to_string(),
                    "\"/tmp/cloacina-packaged-member-fixture/ready\"".to_string()
                )]
            );
            assert_eq!(
                member.grants,
                vec![(
                    "fs".to_string(),
                    vec!["ro:/tmp/cloacina-packaged-member-fixture".to_string()]
                )]
            );

            let reactors =
                crate::computation_graph::packaging_bridge::call_get_reactor_metadata(&handle)
                    .unwrap();
            let reactor = reactors
                .iter()
                .find(|r| r.name == "member_gate")
                .expect("the reactor is declared");
            let member = reactor.member.as_ref().expect("the reactor names a member");
            assert_eq!(member.from, "cloacina-provider-quorum@0.1.0");
            assert_eq!(member.constructor, "quorum");
            assert_eq!(
                member.config,
                vec![("required".to_string(), "2".to_string())]
            );
        }

        /// The in-process load of the server registers the member trigger from
        /// the providers in the package. The trigger polls: skip with no file,
        /// fire with one. The agent path (`open_poll_trigger`) gives the same trigger.
        #[tokio::test]
        #[serial]
        async fn a_packaged_member_trigger_loads_and_polls_on_the_server_and_the_agent() {
            let data_dir = std::path::Path::new("/tmp/cloacina-packaged-member-fixture");
            let _ = std::fs::remove_dir_all(data_dir);
            std::fs::create_dir_all(data_dir).unwrap();

            let reconciler = make_reconciler_with_providers(member_providers());
            let metadata = member_metadata();
            let root = reconciler
                .stage_bundled_providers(&metadata)
                .await
                .unwrap()
                .expect("the providers are staged");
            let handle = member_fixture_handle();
            let view = PackageLoadView {
                triggers: crate::computation_graph::packaging_bridge::call_get_trigger_metadata(
                    &handle,
                )
                .unwrap(),
                reactors: vec![],
                graph: None,
            };

            // The FFI step leaves a member trigger alone.
            let ffi = reconciler
                .step_load_custom_triggers(&metadata, &view, None)
                .unwrap();
            assert!(ffi.is_empty(), "{ffi:?}");

            let names = reconciler
                .step_load_member_triggers(&metadata, &view, Some(&root))
                .await
                .expect("the member trigger loads");
            assert_eq!(names, vec!["FixtureReady".to_string()]);
            let trigger = runtime_of(&reconciler)
                .get_trigger("FixtureReady")
                .expect("registered under its declared name");
            assert_eq!(trigger.workflow_name(), "member_consumer");
            assert_eq!(trigger.poll_interval(), std::time::Duration::from_secs(1));
            assert!(matches!(
                trigger.poll().await.unwrap(),
                crate::trigger::TriggerResult::Skip
            ));
            std::fs::write(data_dir.join("ready"), "go").unwrap();
            assert!(matches!(
                trigger.poll().await.unwrap(),
                crate::trigger::TriggerResult::Fire(_)
            ));

            let agent_root = root.clone();
            let on_agent = tokio::task::spawn_blocking(move || {
                crate::registry::loader::ffi_trigger::FfiTriggerImpl::open_poll_trigger(
                    member_cdylib_path(),
                    "FixtureReady",
                    Some(&agent_root),
                )
            })
            .await
            .unwrap()
            .expect("the agent opens the member trigger");
            assert_eq!(on_agent.name(), "FixtureReady");
            assert!(matches!(
                on_agent.poll().await.unwrap(),
                crate::trigger::TriggerResult::Fire(_)
            ));

            // With no bundled providers, both paths fail and name the trigger.
            let err = reconciler
                .step_load_member_triggers(&metadata, &view, None)
                .await
                .expect_err("no providers: no member");
            assert!(err.to_string().contains("no bundled providers"), "{err}");
            let Err(err) = crate::registry::loader::ffi_trigger::FfiTriggerImpl::open_poll_trigger(
                member_cdylib_path(),
                "FixtureReady",
                None,
            ) else {
                panic!("no providers on the agent: no member");
            };
            assert!(err.contains("FixtureReady"), "{err}");
            let _ = std::fs::remove_dir_all(data_dir);
        }

        /// A member that the provider does not have fails the load. A member of
        /// a different kind also fails it. The error names the member or its kind.
        #[tokio::test]
        #[serial]
        async fn a_missing_or_wrong_kind_trigger_member_fails_by_name() {
            let reconciler = make_reconciler_with_providers(member_providers());
            let root = reconciler
                .stage_bundled_providers(&member_metadata())
                .await
                .unwrap()
                .expect("the providers are staged");
            let load = |from: &str, constructor: &str| {
                crate::registry::loader::load_trigger_constructor_node_pinned_in(
                    &root,
                    "t",
                    from,
                    constructor,
                    vec![("path".to_string(), serde_json::json!("/tmp/x"))],
                    crate::registry::loader::grants::GrantSpec::default(),
                    None,
                    crate::registry::loader::TriggerBinding::default(),
                )
                .map(|_| ())
                .expect_err("the load fails")
                .to_string()
            };
            let err = load("cloacina-provider-sensor@0.1.0", "no_such_member");
            assert!(err.contains("no_such_member"), "{err}");
            let err = load("cloacina-provider-quorum@0.1.0", "quorum");
            assert!(err.contains("not a Trigger"), "{err}");
        }

        /// The member of a packaged reactor loads into the scheduler from the
        /// providers in the package. With no providers, the load fails.
        #[tokio::test]
        #[serial]
        async fn a_packaged_member_reactor_loads_into_the_scheduler() {
            use crate::computation_graph::registry::EndpointRegistry;
            use crate::computation_graph::scheduler::ComputationGraphScheduler;

            let reconciler = make_reconciler_with_providers(member_providers());
            let metadata = member_metadata();
            let root = reconciler
                .stage_bundled_providers(&metadata)
                .await
                .unwrap()
                .expect("the providers are staged");
            let reactors = crate::computation_graph::packaging_bridge::call_get_reactor_metadata(
                &member_fixture_handle(),
            )
            .unwrap();
            let tenant = Some(reconciler.config.default_tenant_id.clone());

            let scheduler = ComputationGraphScheduler::new(EndpointRegistry::new());
            crate::computation_graph::packaging_bridge::dispatch_package_reactors_into_scheduler_in(
                &reactors,
                &scheduler,
                &[],
                tenant.clone(),
                Some(&root),
                None,
            )
            .await
            .expect("the reactor loads with its member");
            assert!(
                scheduler
                    .list_reactors()
                    .await
                    .iter()
                    .any(|r| r.name == "member_gate"),
                "the reactor runs"
            );
            scheduler.shutdown_all().await;

            let empty = tempfile::TempDir::new().unwrap();
            let scheduler = ComputationGraphScheduler::new(EndpointRegistry::new());
            let err = crate::computation_graph::packaging_bridge::dispatch_package_reactors_into_scheduler_in(
                &reactors,
                &scheduler,
                &[],
                tenant,
                Some(empty.path()),
                None,
            )
            .await
            .expect_err("no providers: no member");
            assert!(err.contains("quorum"), "{err}");
            scheduler.shutdown_all().await;
        }

        /// The full good path of Step 5b: provider archive in the package →
        /// unpack → resolve the declared `constructor!` node by name → register.
        /// The node RUNS (it reads the granted file through the sandbox), and
        /// the workflow DAG holds it.
        #[tokio::test]
        #[serial]
        async fn resolves_and_runs_packaged_constructor_node_from_bundled_provider() {
            // The fixture's compile-time config path.
            let data_dir = std::path::Path::new("/tmp/cloacina-packaged-consumer-fixture");
            std::fs::create_dir_all(data_dir).unwrap();
            std::fs::write(data_dir.join("secret.txt"), "bundled secret").unwrap();

            let reconciler = make_reconciler_with_providers(vec![(
                "cloacina-provider-fs".to_string(),
                provider_archive().to_vec(),
            )]);
            let metadata = consumer_metadata();

            reconciler
                .step_load_constructor_nodes(&metadata, consumer_cdylib(), None)
                .await
                .expect("Step 5b resolves the declared constructor node");

            // Registered under (tenant, package, workflow, id) — where the DAG
            // builder looks.
            let runtime = runtime_of(&reconciler);
            let ns = TaskNamespace::new(
                &reconciler.config.default_tenant_id,
                "packaged-consumer-fixture",
                "provider_consumer",
                "reader",
            );
            let task = runtime
                .get_task(&ns)
                .expect("constructor node registered in the runtime registry");

            // The DAG builder assembles a workflow containing the node.
            let workflow = RegistryReconciler::create_workflow_from_host_registry_static(
                &runtime,
                "packaged-consumer-fixture",
                "provider_consumer",
                &reconciler.config.default_tenant_id,
            )
            .expect("workflow builds from the registry");
            assert!(
                workflow
                    .get_task_ids()
                    .iter()
                    .any(|t| t.task_id == "reader"),
                "the resolved constructor node joins the workflow DAG"
            );

            // And the node actually RUNS: the sandboxed read succeeds through the
            // fixture's fs grant.
            let out = task
                .execute(crate::Context::new())
                .await
                .expect("packaged constructor node executes");
            assert_eq!(
                out.get("contents"),
                Some(&serde_json::json!("bundled secret")),
                "read_file resolved from the BUNDLED provider read the granted file"
            );
        }

        /// Fail closed: constructor declarations with NO providers in the
        /// package do not load. This is the hermetic guarantee: the load does
        /// not fall back to other directories.
        #[tokio::test]
        #[serial]
        async fn constructor_decls_without_bundled_providers_fail_closed() {
            let reconciler = make_reconciler_with_providers(vec![]);
            let metadata = consumer_metadata();

            let err = reconciler
                .step_load_constructor_nodes(&metadata, consumer_cdylib(), None)
                .await
                .expect_err("decls without bundled providers must fail closed");
            let msg = format!("{err:?}");
            assert!(
                msg.contains("NO bundled providers"),
                "error should say the bundle is missing, got: {msg}"
            );
        }

        // (The constructor-free fast path — empty declarations → immediate Ok —
        // is covered implicitly by every existing reconciler test that loads a
        // constructor-free package through load_package unchanged.)
    }

    // ── CLOACINA-T-1437: each phase of `load_package`, through `load_package` ──

    mod load_phases {
        use super::*;
        use crate::registry::WorkflowRegistry;
        use crate::registry::reconciler::PackageLoadMode;
        use crate::registry::traits::{LoadSignature, LoadSignatureRefusal};
        use crate::registry::types::LoadedWorkflow;
        use crate::registry::workflow_registry::StoredDescription;
        use async_trait::async_trait;

        /// A registry that holds one package: its archive, its library, the
        /// answer of the signature check and its metadata document.
        #[derive(Default)]
        struct OnePackageRegistry {
            archive: Option<Vec<u8>>,
            library: Option<Vec<u8>>,
            /// `None`: the signature passes. `Some(code)`: the check refuses it with the code.
            refused_signature: Option<&'static str>,
            document: Option<StoredDescription>,
        }

        #[async_trait]
        impl WorkflowRegistry for OnePackageRegistry {
            async fn register_workflow(
                &mut self,
                _package_data: Vec<u8>,
            ) -> Result<WorkflowPackageId, RegistryError> {
                unimplemented!("stub")
            }
            async fn get_workflow(
                &self,
                _package_name: &str,
                _version: &str,
            ) -> Result<Option<LoadedWorkflow>, RegistryError> {
                Ok(self.archive.clone().map(|package_data| LoadedWorkflow {
                    metadata: make_test_metadata(),
                    package_data,
                    compiled_data: self.library.clone(),
                }))
            }
            async fn list_workflows(&self) -> Result<Vec<WorkflowMetadata>, RegistryError> {
                Ok(vec![])
            }
            async fn unregister_workflow(
                &mut self,
                _package_name: &str,
                _version: &str,
            ) -> Result<(), RegistryError> {
                Ok(())
            }
            async fn verify_package_signature(
                &self,
                _package_data: &[u8],
                _org_ids: &[crate::UniversalUuid],
                _trust_database: Option<&crate::Database>,
            ) -> Result<Result<LoadSignature, LoadSignatureRefusal>, RegistryError> {
                Ok(match self.refused_signature {
                    None => Ok(LoadSignature {
                        package_hash: "hash-1".to_string(),
                        signer_fingerprint: "fp-1".to_string(),
                        trusted_by: crate::UniversalUuid::new_v4(),
                    }),
                    Some(code) => Err(LoadSignatureRefusal {
                        code,
                        reason: format!("refused: {code}"),
                    }),
                })
            }
            async fn get_package_description(
                &self,
                _package_id: WorkflowPackageId,
            ) -> Result<Option<StoredDescription>, RegistryError> {
                Ok(self.document.clone())
            }
        }

        /// Packs a package whose `package.toml` has `metadata` as its
        /// `[metadata]` table, and gives the bytes of the archive.
        fn pack(metadata: &str) -> Vec<u8> {
            let src = tempfile::TempDir::new().unwrap();
            let pkg = src.path().join("pkg");
            std::fs::create_dir_all(pkg.join("src")).unwrap();
            std::fs::write(
                pkg.join("package.toml"),
                format!(
                    "[package]\nname = \"test-pkg\"\nversion = \"1.0.0\"\n\
                     interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
                     extension = \"cloacina\"\n\n[metadata]\n{metadata}"
                ),
            )
            .unwrap();
            std::fs::write(pkg.join("src/lib.rs"), "// stub").unwrap();
            let out = src.path().join("pkg.cloacina");
            fidius_core::package::pack_package(&pkg, Some(&out)).unwrap();
            std::fs::read(out).unwrap()
        }

        fn reconciler_for(
            registry: OnePackageRegistry,
            config: ReconcilerConfig,
        ) -> (RegistryReconciler, Arc<RecordingCronRegistrar>) {
            let schedules = Arc::new(RecordingCronRegistrar::default());
            let (_tx, rx) = tokio::sync::watch::channel(false);
            let mut reconciler = RegistryReconciler::new(Arc::new(registry), config, rx)
                .expect("create reconciler")
                .with_runtime(Arc::new(Runtime::empty()))
                .with_cron_registrar(schedules.clone());
            reconciler.placement_check = None;
            (reconciler, schedules)
        }

        fn signed() -> ReconcilerConfig {
            ReconcilerConfig {
                require_signatures: true,
                ..ReconcilerConfig::default()
            }
        }

        async fn load_error(
            reconciler: &RegistryReconciler,
            metadata: &WorkflowMetadata,
        ) -> String {
            let err = reconciler
                .load_package(metadata.clone())
                .await
                .expect_err("the load fails");
            assert!(reconciler.loaded_packages.read().await.is_empty());
            assert!(
                reconciler.loaded_signatures.read().await.is_empty(),
                "a failed load keeps no signature"
            );
            err.to_string()
        }

        #[tokio::test]
        async fn a_package_the_registry_does_not_hold_is_not_found() {
            let (reconciler, _) =
                reconciler_for(OnePackageRegistry::default(), ReconcilerConfig::default());
            let err = reconciler
                .load_package(make_test_metadata())
                .await
                .expect_err("not found");
            assert!(
                matches!(err, RegistryError::PackageNotFound { .. }),
                "{err}"
            );
        }

        #[tokio::test]
        async fn a_refused_signature_fails_the_load_with_its_code() {
            let registry = OnePackageRegistry {
                archive: Some(pack("language = \"rust\"\n")),
                refused_signature: Some("missing_signature"),
                ..Default::default()
            };
            let (reconciler, _) = reconciler_for(registry, signed());
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(
                message.contains(
                    "package test-pkg v1.0.0 has no signature that passes the load check \
                     (missing_signature): refused: missing_signature; refusing to load"
                ),
                "{message}"
            );
        }

        #[tokio::test]
        async fn an_archive_that_does_not_unpack_fails_the_load() {
            let registry = OnePackageRegistry {
                archive: Some(b"not an archive".to_vec()),
                ..Default::default()
            };
            let (reconciler, _) = reconciler_for(registry, signed());
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(
                message.contains("Failed to unpack source archive"),
                "{message}"
            );
        }

        #[tokio::test]
        async fn a_removed_manifest_key_fails_with_the_migration_hint() {
            let registry = OnePackageRegistry {
                archive: Some(pack("language = \"rust\"\npackage_type = \"workflow\"\n")),
                ..Default::default()
            };
            let (reconciler, _) = reconciler_for(registry, signed());
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(
                message.contains("Failed to load package.toml for test-pkg"),
                "{message}"
            );
            assert!(message.contains("`package_type` was removed"), "{message}");
        }

        #[tokio::test]
        async fn a_python_package_is_refused_on_a_host_that_runs_no_python() {
            let registry = OnePackageRegistry {
                archive: Some(pack("language = \"python\"\nworkflow_name = \"wf\"\n")),
                ..Default::default()
            };
            let config = ReconcilerConfig {
                no_python_packages: Some("this host has no Python".to_string()),
                ..signed()
            };
            let (reconciler, _) = reconciler_for(registry, config);
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(
                message.contains(
                    "package test-pkg v1.0.0 is refused: it is a Python package, and this \
                     host has no Python"
                ),
                "{message}"
            );
        }

        #[tokio::test]
        async fn a_package_of_an_unknown_language_fails_after_the_signature_check() {
            let registry = OnePackageRegistry {
                archive: Some(pack("language = \"cobol\"\n")),
                ..Default::default()
            };
            let (reconciler, _) = reconciler_for(registry, signed());
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(
                message.contains(
                    "Unsupported package language 'cobol' for package test-pkg — only \
                     'rust' and 'python' are supported"
                ),
                "{message}"
            );
        }

        #[tokio::test]
        async fn a_rust_package_with_no_library_fails_the_load() {
            let registry = OnePackageRegistry {
                archive: Some(pack("language = \"rust\"\nworkflow_name = \"wf\"\n")),
                ..Default::default()
            };
            let (reconciler, _) = reconciler_for(registry, signed());
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(
                message.contains("Rust package test-pkg v1.0.0 has no compiled_data"),
                "{message}"
            );
        }

        #[tokio::test]
        async fn a_rust_library_that_does_not_open_names_the_artifact() {
            let registry = OnePackageRegistry {
                archive: Some(pack("language = \"rust\"\nworkflow_name = \"wf\"\n")),
                library: Some(b"not a library".to_vec()),
                ..Default::default()
            };
            let (reconciler, _) = reconciler_for(registry, signed());
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(
                message.contains("loading test-pkg v1.0.0 from primary build"),
                "{message}"
            );
        }

        #[tokio::test]
        async fn a_python_workflow_package_needs_a_python_runtime() {
            let registry = OnePackageRegistry {
                archive: Some(pack("language = \"python\"\nworkflow_name = \"wf\"\n")),
                ..Default::default()
            };
            let (reconciler, _) = reconciler_for(registry, signed());
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(
                message.contains("Python package test-pkg received but no PythonRuntime"),
                "{message}"
            );
        }

        #[tokio::test]
        async fn a_python_graph_package_needs_a_python_runtime() {
            let registry = OnePackageRegistry {
                archive: Some(pack(
                    "language = \"python\"\ngraph_name = \"g\"\nentry_module = \"g.graph\"\n",
                )),
                ..Default::default()
            };
            let (reconciler, _) = reconciler_for(registry, signed());
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(
                message.contains("Python CG package test-pkg received but no PythonRuntime"),
                "{message}"
            );
        }

        /// A metadata document with one cron trigger, one task and, when
        /// `with_reactor`, a reactor.
        fn document(with_reactor: bool) -> StoredDescription {
            let mut value = serde_json::json!({
                "format_version": crate::registry::PACKAGE_DESCRIPTION_VERSION,
                "language": "rust",
                "described_by": "test",
                "package_name": "test-pkg",
                "workflow_name": "wf",
                "tasks": [{
                    "index": 0,
                    "id": "only",
                    "namespaced_id_template": "{tenant}::test-pkg::wf::only",
                    "dependencies": [],
                    "description": "",
                    "source_location": "",
                    "trigger_rules": { "type": "Always" },
                    "requires_handle": false,
                    "retry_policy": crate::retry::RetryPolicy::default(),
                    "timeout_seconds": null,
                    "inline": false,
                }],
                "triggers": [{
                    "name": "nightly",
                    "workflow_name": "wf",
                    "package_name": "test-pkg",
                    "poll_interval": "60s",
                    "cron_expression": "0 2 * * *",
                    "allow_concurrent": false,
                }],
            });
            if with_reactor {
                value["reactors"] = serde_json::json!([{
                    "name": "rx",
                    "package_name": "test-pkg",
                    "reaction_mode": "when_any",
                    "accumulators": [],
                }]);
            }
            let document: crate::registry::PackageDescription =
                serde_json::from_value(value).unwrap();
            StoredDescription {
                version: Some(document.format_version),
                document: Some(document),
                describe_error: None,
            }
        }

        fn metadata_only(
            registry: OnePackageRegistry,
        ) -> (RegistryReconciler, Arc<RecordingCronRegistrar>) {
            let config = ReconcilerConfig {
                package_load_mode: PackageLoadMode::MetadataOnly,
                ..signed()
            };
            reconciler_for(registry, config)
        }

        /// A load that passes each phase tracks the package with its
        /// schedules and keeps its signature. The unload removes both.
        #[tokio::test]
        async fn a_good_load_tracks_the_package_and_keeps_its_signature() {
            let registry = OnePackageRegistry {
                archive: Some(pack("language = \"rust\"\nworkflow_name = \"wf\"\n")),
                document: Some(document(false)),
                ..Default::default()
            };
            let (reconciler, schedules) = metadata_only(registry);
            let metadata = make_test_metadata();
            reconciler
                .load_package(metadata.clone())
                .await
                .expect("the load passes");

            let state = reconciler.loaded_packages.read().await[&metadata.id].clone();
            assert_eq!(state.cron_schedule_ids, vec!["schedule-1".to_string()]);
            assert_eq!(state.workflow_name.as_deref(), Some("wf"));
            assert!(
                reconciler
                    .loaded_signatures
                    .read()
                    .await
                    .contains_key(&metadata.id)
            );
            assert!(schedules.unregisters.lock().unwrap().is_empty());

            reconciler
                .unload_package(metadata.id)
                .await
                .expect("unload");
            assert!(reconciler.loaded_signatures.read().await.is_empty());
            assert_eq!(
                *schedules.unregisters.lock().unwrap(),
                vec!["schedule-1".to_string()]
            );
        }

        /// A load that fails after it made a schedule row deletes the row,
        /// drops the signature and tracks nothing (CLOACINA-T-0918).
        #[tokio::test]
        async fn a_failed_load_rolls_back_its_schedule_rows_and_its_signature() {
            let registry = OnePackageRegistry {
                archive: Some(pack("language = \"rust\"\nworkflow_name = \"wf\"\n")),
                document: Some(document(true)),
                ..Default::default()
            };
            let (reconciler, schedules) = metadata_only(registry);
            let message = load_error(&reconciler, &make_test_metadata()).await;
            assert!(message.contains("graph runner"), "{message}");
            assert_eq!(schedules.calls.lock().unwrap().len(), 1);
            assert_eq!(
                *schedules.unregisters.lock().unwrap(),
                vec!["schedule-1".to_string()]
            );
        }
    }

    // ── CLOACINA-T-1437: each phase of `unload_package` ─────────────────────

    #[tokio::test]
    async fn unload_of_a_package_that_is_not_loaded_is_not_found() {
        let reconciler = make_test_reconciler();
        let err = reconciler
            .unload_package(Uuid::new_v4())
            .await
            .expect_err("not loaded");
        assert!(
            matches!(err, RegistryError::PackageNotFound { .. }),
            "{err}"
        );
    }

    /// The unload removes the workflow, the trigger-less graphs, the graph,
    /// the triggers and the tasks of the package from the runtime. It keeps
    /// the workflow name for the subscription pass.
    #[tokio::test]
    async fn unload_removes_each_part_of_the_package_from_the_runtime() {
        let reconciler = make_test_reconciler();
        let runtime = runtime_of(&reconciler);
        let metadata = make_test_metadata();
        let ns = TaskNamespace::new("public", "test-pkg", "wf", "only");
        runtime.register_task(ns.clone(), || -> Arc<dyn crate::Task> {
            unreachable!("not built")
        });
        runtime.register_trigger(
            "tick".to_string(),
            || -> Arc<dyn crate::trigger::Trigger> { unreachable!("not built") },
        );
        reconciler.loaded_packages.write().await.insert(
            metadata.id,
            PackageState {
                metadata: metadata.clone(),
                task_namespaces: vec![ns.clone()],
                workflow_name: Some("wf".to_string()),
                trigger_names: vec!["tick".to_string()],
                graph_name: None,
                reactor_names: vec![],
                cron_schedule_ids: vec![],
                triggerless_graph_names: vec![],
            },
        );

        reconciler
            .unload_package(metadata.id)
            .await
            .expect("unload");

        assert!(runtime.get_task(&ns).is_none());
        assert!(runtime.trigger_names().is_empty());
        assert!(reconciler.loaded_packages.read().await.is_empty());
        assert_eq!(
            *reconciler.unloaded_subscription_workflows.lock().await,
            vec!["wf".to_string()]
        );
    }
}
