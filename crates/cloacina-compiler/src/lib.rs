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

//! The cloacina-compiler library. It exposes the entry point `run()`, so the
//! integration tests and the binary use the same code path.
//!
//! # What the binary does
//!
//! `cloacina-compiler` builds uploaded packages. It polls the database for
//! packages with `build_status = pending` and claims one. It builds the
//! package and keeps a heartbeat while it builds. A Rust package gets a
//! `cargo` build. For a Python package with a lock file and no `vendor/`
//! folder, the compiler vendors the dependencies.
//!
//! The compiler then writes the result to `workflow_packages`, or marks the
//! build as failed. A sweeper resets each claim with a stale heartbeat. The
//! compiler serves `/health`, `/v1/status` and `/metrics` on a local
//! listener. It runs no migration: at start, it waits until the server has
//! migrated the schema.
//!
//! [`run_one_shot`] is the other way to run it, in a build Job or a build
//! container. With `--build-id`, it builds one row that the server claimed.
//! With `--maintenance`, it runs the describe and interface passes once.
//! Then it ends.
//!
//! # How it relates to the other binaries
//!
//! - `cloacina-server` takes the uploads and loads what the compiler wrote.
//!   Only the server migrates the database.
//! - `cloacinactl compiler start` resolves the settings and execs
//!   `cloacina-compiler`. `cloacinactl compiler status` and `health` read its
//!   local listener.
//! - The compiler reads the metadata of a package in a child process. So the
//!   compiler process does not run tenant code. Tenant tasks run on
//!   `cloacina-agent`.
//!
//! # Main modules
//!
//! - `loopp`: the build loop, the stale-heartbeat sweeper, and the describe
//!   and interface passes over packages that are already built.
//! - `build`: unpack the source, build it, return the library.
//! - `builder_key`: the key that signs the builds.
//! - `describe`: the child process that reads the metadata of a built
//!   package.
//! - `doc_parse` and `param_parse`: read the task docs and the Python
//!   workflow params from the package source.
//! - `python`: vendor the dependencies of a Python package.
//! - `oneshot`: the `--build-id` and `--maintenance` modes.
//! - `fetch` and `sources`: the fetch container of a build Job, which fetches
//!   with the tenant's package sources, and its hand-off to the build. A
//!   maintenance build has one too (CLOACINA-T-1496).
//! - [`schema_wait`], `health` and `config`: the start-up check, the local
//!   listener and the settings.

mod build;
mod builder_key;
mod config;
mod describe;
mod doc_parse;
mod fetch;
mod health;
mod loopp;
mod oneshot;
mod param_parse;
mod python;
pub mod schema_wait;
mod sources;
#[cfg(all(test, unix))]
mod test_script;
mod toolchain;

pub use build::{BuildOutcome, execute_build};
pub use builder_key::{author_source, given_builder_key};
pub use cloacina_workflow_plugin::python_vendor::WheelSource;
pub use config::{
    AuthorSource, BuildRlimits, BuilderKeySource, CompilerConfig, DEFAULT_BUILD_RLIMIT_MEM,
    DEFAULT_BUILD_RLIMIT_PROCS, DEFAULT_DESCRIBE_TIMEOUT_S, SCCACHE_CHILD_ENV, sccache_child_env,
};
pub use describe::{DESCRIBE_MODE, install_extra_ca_bundle, run_child as run_describe_child};
pub use fetch::{FetchOnly, MaintenanceFetchEnd};
pub use loopp::{MAX_FETCH_TRIES, describe_pass, interface_pass};
pub use oneshot::{
    BUILD_FAILED_EXIT, BuildIdEnd, MaintenanceEnd, OneShot, run_build_fetched, run_build_id,
    run_fetch, run_maintenance, run_maintenance_fetch, run_maintenance_fetched,
};
pub use python::PythonVendorConfig;
pub use sources::Handoff;

use std::sync::Arc;

use anyhow::{Context, Result};
use cloacina::dal::PackageBlobStore;
use cloacina::database::Database;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use tokio_util::sync::CancellationToken;
use tracing::info;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

/// Start the compiler service. It returns when it gets SIGINT or SIGTERM.
// Cognitive complexity 29 (limit 25), 8 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn run(config: CompilerConfig) -> Result<()> {
    let log_guard = install_logging(&config)?;

    // Install the Prometheus recorder before any metric emit fires.
    // Shared `/metrics` endpoint piggybacks on the existing health
    // listener (no separate port). COLLIERY-I-0108 / CLOACINA-T-0591.
    let metrics_handle = metrics_exporter_prometheus::PrometheusBuilder::new()
        .install_recorder()
        .context("failed to install Prometheus metrics recorder")?;
    register_compiler_metrics();

    info!(
        bind = %config.bind,
        poll_interval = ?config.poll_interval,
        heartbeat_interval = ?config.heartbeat_interval,
        stale_threshold = ?config.stale_threshold,
        sweep_interval = ?config.sweep_interval,
        compiler_instance_id = %config.compiler_instance_id,
        "cloacina-compiler starting"
    );

    // CLOACINA-T-0575: rlimits are Linux-only kernel-enforced. On non-Linux
    // dev hosts we still build and run, but the resource ceiling is
    // unenforced; warn once so the operator can't miss it.
    #[cfg(not(target_os = "linux"))]
    tracing::warn!(
        "non-Linux build host: --build-rlimit-* values are ignored \
         (setrlimit hook is Linux-only per ADR-0005). The wall-clock \
         timeout from --build-timeout-s is the only resource bound."
    );

    // CLOACINA-T-1643: a default `rustc` older than the Cloacina crates need
    // fails each Rust build. Say so now; a compiler can still build Python
    // packages, so this does not stop the start.
    toolchain::check_at_start(&build::child_policy(&config)).await;

    let shutdown = CancellationToken::new();

    // Local HTTP endpoint for status / health / metrics probes —
    // cloacinactl compiler status / health talk to this, Prometheus
    // scrapes /metrics from the same listener (CLOACINA-T-0591).
    // CLOACINA-T-1626: the listener starts before the registry opens, so
    // that `/v1/status` answers while the compiler waits for its schema.
    let status = health::StatusSource::default();
    // CLOACINA-T-1025: with `--metrics-bind`, `/metrics` moves to its own
    // listener and the health listener stops serving it.
    if let Some(metrics_bind) = config.metrics_bind {
        tokio::spawn(health::serve_metrics(
            metrics_bind,
            metrics_handle.clone(),
            shutdown.clone(),
        ));
    }
    let http_handle = tokio::spawn(health::serve(
        config.bind,
        status.clone(),
        config
            .tenant_schema
            .clone()
            .unwrap_or_else(|| "public".to_string()),
        metrics_handle,
        config.metrics_bind.is_none(),
        shutdown.clone(),
    ));

    let on_missing = status.clone();
    let database = open_database(&config, schema_wait::MissingSchema::Wait, move || {
        on_missing.schema_missing()
    })
    .await?;
    let keys = builder_key::service_keys(&config, &database).await?;
    let registry = open_registry(&database, keys)?;
    status.ready(Arc::clone(&registry));

    let signal_shutdown = shutdown.clone();
    tokio::spawn(async move {
        if let Ok(()) = tokio::signal::ctrl_c().await {
            info!("SIGINT — shutting down");
            signal_shutdown.cancel();
        }
    });

    // Main loop: per-target scan-and-fill (CLOACINA-T-0780) when --build-target is
    // set, else the primary claim → build → mark queue + sweeper loop.
    let schema_watch = loopp::SchemaWatch { database, status };
    if config.build_target.is_some() {
        loopp::run_per_target(registry, schema_watch, config, shutdown.clone()).await?;
    } else {
        loopp::run(registry, schema_watch, config, shutdown.clone()).await?;
    }

    shutdown.cancel();
    if let Err(e) = http_handle.await {
        tracing::warn!(%e, "http task exited with error");
    }

    drop(log_guard);
    Ok(())
}

/// Open the database of the compiler schema, and wait for the migration of the
/// server.
async fn open_database(
    config: &CompilerConfig,
    missing: schema_wait::MissingSchema,
    on_missing: impl FnOnce(),
) -> Result<Database> {
    // CLOACINA-T-0779: a tenant-scoped compiler binds to that tenant's Postgres
    // schema (build isolation — it claims/builds ONLY that tenant's packages).
    let database = match &config.tenant_schema {
        // `public` is a tenant like the others (CLOACINA-T-1063): the server
        // starts its compiler with the build role of `public`, which cannot
        // migrate. The schema check refuses the name `public` for a tenant
        // schema, so it is opened as the default schema.
        Some(schema) if schema == "public" => {
            info!(
                tenant_schema = "public",
                "compiler scoped to the public schema (build isolation)"
            );
            // CLOACINA-T-1206: an unknown URL is an error, not a panic.
            Database::try_new_with_schema(&config.database_url, "", 5, None)
                .map_err(|e| anyhow::anyhow!("failed to open the database: {e}"))?
        }
        Some(schema) => {
            info!(tenant_schema = %schema, "compiler scoped to tenant schema (build isolation)");
            // CLOACINA-T-1626: a `search_path` that names a schema that does
            // not exist resolves each table in `public`. The strict check of
            // the pool (on in each process, CLOACINA-T-1686) makes each
            // checkout fail then, so this compiler never claims the packages
            // of `public`: not at start, and not when its tenant is removed
            // while it runs.
            let database = Database::try_new_with_schema(&config.database_url, "", 5, Some(schema))
                .map_err(|e| anyhow::anyhow!("failed to open schema for tenant '{schema}': {e}"))?;
            schema_wait::wait_for_tenant_schema(
                &database,
                schema,
                missing,
                &schema_wait::WaitSettings::default(),
                on_missing,
            )
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
            database
        }
        None => Database::try_new_with_schema(&config.database_url, "", 5, None)
            .map_err(|e| anyhow::anyhow!("failed to open the database: {e}"))?,
    };
    // CLOACINA-T-1087: the compiler runs no migration, in any mode. Only the
    // server migrates. A compiler upgraded before the server waits for the
    // server's migration; a schema too new for it stops it at once.
    schema_wait::wait_for_schema(&database, &schema_wait::WaitSettings::default())
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    Ok(database)
}

/// The registry, with the keys of this compiler. The build loop and the
/// `/v1/status` endpoint share it.
fn open_registry(
    database: &Database,
    keys: builder_key::Keys,
) -> Result<Arc<WorkflowRegistryImpl<PackageBlobStore>>> {
    let storage = PackageBlobStore::new(database.clone());
    let registry = WorkflowRegistryImpl::new(storage, database.clone())
        .map_err(|e| anyhow::anyhow!("failed to construct workflow registry: {e}"))?;
    Ok(Arc::new(
        registry
            .author_trust(keys.authors)
            .builder_key(keys.builder),
    ))
}

/// Run one one-shot mode and end (CLOACINA-T-1408): `--build-id` or
/// `--maintenance`. No health listener and no metrics listener start. It
/// returns an error only when it cannot open, read or write the database.
/// Then the binary exits 1. Else it returns the exit code: for `--build-id`,
/// [`BUILD_FAILED_EXIT`] when the row ends `failed` (CLOACINA-T-1503), and 0
/// in every other case.
pub async fn run_one_shot(config: CompilerConfig, mode: OneShot) -> Result<u8> {
    let log_guard = install_logging(&config)?;
    info!(
        mode = ?mode,
        tenant_schema = ?config.tenant_schema,
        compiler_instance_id = %config.compiler_instance_id,
        "cloacina-compiler starting in one-shot mode"
    );
    let database = open_database(&config, schema_wait::MissingSchema::Fail, || {}).await?;
    let registry = open_registry(&database, builder_key::job_keys(&config, &database).await?)?;
    let result = match mode {
        OneShot::BuildId(package_id) => run_build_id(registry, package_id, &config)
            .await
            .map(|end| build_id_exit(package_id, &end, "one-shot build ended"))
            .map_err(|e| {
                anyhow::anyhow!("build {package_id}: the row cannot be read or written: {e}")
            }),
        OneShot::Fetch(package_id, fetch) => run_fetch(&registry, package_id, &config, &fetch)
            .await
            .map(|end| build_id_exit(package_id, &end, "one-shot fetch ended"))
            .map_err(|e| {
                anyhow::anyhow!("fetch {package_id}: the row cannot be read or written: {e}")
            }),
        OneShot::BuildFetched(package_id, fetch_dir) => {
            run_build_fetched(registry, package_id, &config, &fetch_dir)
                .await
                .map(|end| build_id_exit(package_id, &end, "one-shot build ended"))
                .map_err(|e| {
                    anyhow::anyhow!("build {package_id}: the row cannot be read or written: {e}")
                })
        }
        OneShot::Maintenance => run_maintenance(&registry, &config)
            .await
            .map(|end| {
                info!(
                    described = end.described,
                    interface_checked = end.interface_checked,
                    "maintenance ended"
                );
                0
            })
            .map_err(|e| {
                anyhow::anyhow!("maintenance: the database cannot be read or written: {e}")
            }),
        OneShot::MaintenanceFetch(fetch) => run_maintenance_fetch(&registry, &config, &fetch)
            .await
            .map(|end| {
                info!(
                    fetched = end.fetched,
                    failed = end.failed,
                    "maintenance fetch ended"
                );
                0
            })
            .map_err(|e| anyhow::anyhow!("maintenance fetch: {e}")),
        OneShot::MaintenanceFetched(fetch_dir) => {
            run_maintenance_fetched(&registry, &config, &fetch_dir)
                .await
                .map(|end| {
                    info!(
                        described = end.described,
                        interface_checked = end.interface_checked,
                        "maintenance ended"
                    );
                    0
                })
                .map_err(|e| anyhow::anyhow!("maintenance: {e}"))
        }
    };
    if let Err(e) = &result {
        tracing::error!("{e:#}");
    }
    drop(log_guard);
    result
}

/// Log the end of a `--build-id` run and give its exit code.
fn build_id_exit(package_id: uuid::Uuid, end: &BuildIdEnd, message: &str) -> u8 {
    let code = end.exit_code();
    info!(%package_id, ?end, exit_code = code, "{message}");
    code
}

/// Register HELP and TYPE for each `cloacina_compiler_*` metric, so that
/// promtool sees a complete exposition. The code that emits the metrics is in
/// `loopp.rs` and `build.rs`. See COLLIERY-I-0108 / CLOACINA-T-0591.
fn register_compiler_metrics() {
    metrics::describe_counter!(
        "cloacina_compiler_builds_total",
        "Total cargo builds executed by the compiler. `status` ∈ \
         `ok`, `failed`, `timed_out`. Timeouts leave the row for the \
         stale-build sweeper rather than marking it terminally failed."
    );
    metrics::describe_histogram!(
        "cloacina_compiler_build_duration_seconds",
        "Wall-clock duration of `execute_build` — covers the cargo \
         subprocess from spawn through artifact persistence. \
         Independent of the result status."
    );
    metrics::describe_gauge!(
        "cloacina_compiler_queue_depth",
        "Build queue size by state. `state` ∈ `queued`, `building`. \
         SQL-derived — re-seeded every sweep tick from `compiled_data` \
         row counts (REC-06 pattern), so it cannot drift on crash."
    );
    metrics::describe_counter!(
        "cloacina_compiler_sweep_resets_total",
        "Stale builds reset to `pending` by the sweeper — one increment \
         per row reclaimed (paired with T-0522). Sustained non-zero \
         rate indicates worker crashes or hung builds."
    );
    metrics::describe_counter!(
        "cloacina_compiler_describes_total",
        "Describes of packages that were built before the metadata document \
         existed, from their stored build. `status` ∈ `ok`, `failed`. A \
         failed describe is recorded on the package (`describe_error`)."
    );
    metrics::describe_counter!(
        "cloacina_compiler_interface_checks_total",
        "Rust packages in service built for another plugin interface \
         (CLOACINA-T-1085). `status` ∈ `rebuilt` (the rebuild from kept \
         source has this interface), `needs_new_build` (the package is \
         marked: its team publishes again)."
    );
    metrics::describe_counter!(
        "cloacina_compiler_heartbeat_failures_total",
        "Heartbeat-update failures from the builder. Repeated failures \
         starve the row's `build_claimed_at` field and the sweeper will \
         eventually reclaim it."
    );
}

fn install_logging(config: &CompilerConfig) -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let logs_dir = config.home.join("logs");
    std::fs::create_dir_all(&logs_dir)
        .with_context(|| format!("failed to create logs dir {}", logs_dir.display()))?;

    // Daily-rotated file appender with optional retention via
    // `max_log_files`. `log_retention_days == 0` disables pruning per
    // operator opt-out; otherwise the appender keeps the most recent N
    // files and prunes the oldest automatically. CLOACINA-T-0592.
    let mut builder = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("compiler")
        .filename_suffix("log");
    if config.log_retention_days > 0 {
        builder = builder.max_log_files(config.log_retention_days as usize);
    }
    let file_appender = builder.build(&logs_dir).with_context(|| {
        format!(
            "failed to build rolling log appender in {}",
            logs_dir.display()
        )
    })?;
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    let filter = if config.verbose {
        EnvFilter::new("debug")
    } else {
        cloacina::logging::env_filter_from_env()
    };

    let file_layer = fmt::layer().with_ansi(false).with_writer(non_blocking);
    let stderr_layer = fmt::layer().with_writer(std::io::stderr);

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .try_init();

    Ok(guard)
}
