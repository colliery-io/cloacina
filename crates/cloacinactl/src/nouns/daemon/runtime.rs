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

//! Daemon mode: a small local scheduler.
//!
//! The daemon watches directories for `.cloacina` packages, and loads them
//! through the reconciler. It registers the custom poll triggers that a
//! package declares over FFI with the poll scheduler.
//! `RegistryReconciler::step_load_cron_triggers` registers the cron triggers
//! at load time (CLOACINA-T-0553). So this module handles only the triggers that are
//! not cron. The daemon keeps its state in SQLite, and the packages on the
//! filesystem.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tracing::{debug, error, info, warn};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

use cloacina::registry::{
    FilesystemWorkflowRegistry, ReconcileResult, ReconcilerConfig, RegistryReconciler,
};
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};

use super::watcher::PackageWatcher;
use crate::nouns::config::{CloacinaConfig, DaemonSection};

/// Merge the watch directories of all sources, and remove duplicates.
///
/// The order is: packages_dir (always first), then the CLI directories, then
/// the configuration directories.
pub(crate) fn collect_watch_dirs(
    packages_dir: &Path,
    cli_dirs: &[PathBuf],
    config_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut dirs = vec![packages_dir.to_path_buf()];
    for dir in cli_dirs.iter().chain(config_dirs.iter()) {
        if !dirs.contains(dir) {
            dirs.push(dir.clone());
        }
    }
    dirs
}

/// Compare the watch directories, and apply the changes to the watcher.
///
/// It returns the new set of watch directories. On a failure it logs a
/// warning, but it never returns an error, so the daemon keeps running.
// Cognitive complexity 35 (limit 25), 7 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) fn apply_watch_dir_changes(
    watcher: &mut PackageWatcher,
    current: &[PathBuf],
    new: &[PathBuf],
) {
    for dir in new {
        if !current.contains(dir) {
            if let Err(e) = watcher.watch_dir(dir) {
                warn!("Failed to watch new directory {}: {}", dir.display(), e);
            } else {
                info!("Added watch directory: {}", dir.display());
            }
        }
    }
    for dir in current {
        if !new.contains(dir) {
            if let Err(e) = watcher.unwatch_dir(dir) {
                warn!("Failed to unwatch directory {}: {}", dir.display(), e);
            } else {
                info!("Removed watch directory: {}", dir.display());
            }
        }
    }
}

/// The poll interval of the daemon, in milliseconds: `--poll-interval`, else
/// `daemon.poll_interval_ms` of config.toml (500 by default). It sets the
/// periodic reconcile and the cron poll interval (CLOACINA-T-1204).
pub(crate) fn resolve_poll_interval_ms(flag: Option<u64>, daemon_cfg: &DaemonSection) -> u64 {
    flag.unwrap_or(daemon_cfg.poll_interval_ms)
}

/// The log filter of the daemon (CLOACINA-T-1204). `--verbose` gives
/// `debug`. Else it is `RUST_LOG`, when it parses. Else it is
/// `daemon.log_level` of config.toml (`info` by default).
pub(crate) fn log_filter(
    verbose: bool,
    rust_log: Option<&str>,
    daemon_cfg: &DaemonSection,
) -> Result<EnvFilter> {
    if verbose {
        return Ok(EnvFilter::new("debug"));
    }
    if let Some(filter) = rust_log.and_then(|v| cloacina::logging::env_filter(v).ok()) {
        return Ok(filter);
    }
    cloacina::logging::env_filter(&daemon_cfg.log_level).with_context(|| {
        format!(
            "daemon.log_level = {:?} in config.toml is not a log level",
            daemon_cfg.log_level
        )
    })
}

/// The runner settings of the daemon, from the `[daemon]` keys of
/// config.toml and the poll interval (CLOACINA-T-1204).
pub(crate) fn runner_config(
    daemon_cfg: &DaemonSection,
    poll_interval_ms: u64,
) -> Result<DefaultRunnerConfig> {
    let lost_threshold = i32::try_from(daemon_cfg.cron_lost_threshold_min).with_context(|| {
        format!(
            "daemon.cron_lost_threshold_min = {} in config.toml is too large",
            daemon_cfg.cron_lost_threshold_min
        )
    })?;
    let mut config_builder = DefaultRunnerConfig::builder()
        .cron_poll_interval(Duration::from_millis(poll_interval_ms))
        .trigger_base_poll_interval(Duration::from_millis(daemon_cfg.trigger_poll_interval_ms))
        .cron_recovery_interval(Duration::from_secs(daemon_cfg.cron_recovery_interval_s))
        .cron_lost_threshold_minutes(lost_threshold);
    if let Some(max_catchup) = daemon_cfg.cron_max_catchup {
        config_builder = config_builder.cron_max_catchup_executions(max_catchup as usize);
    }
    config_builder
        .build()
        .context("Invalid runner configuration")
}

/// Why the daemon refuses a package that declares a computation graph or a
/// reactor (CLOACINA-T-1229): it has no graph scheduler.
pub(crate) const NO_GRAPH_SUPPORT: &str = "cloacinactl daemon has no computation graph support \
     (run graph packages on cloacina-server)";

/// Why the daemon refuses a Rust package (CLOACINA-T-1230): it does not
/// build Rust packages, and a package in a watch directory holds only source.
pub(crate) const NO_RUST_PACKAGES: &str = "cloacinactl daemon runs only Python packages: it \
     does not build Rust packages (run Rust packages on cloacina-server)";

/// Why a daemon built without the `python` feature refuses a Python package
/// (CLOACINA-T-1230).
pub(crate) const NO_PYTHON_FEATURE: &str = "this cloacinactl is built without the `python` \
     feature, so its daemon runs no Python packages (build it with the default features, for \
     example `cargo install cloacinactl`)";

/// The reconciler settings of the daemon: its interval, no computation
/// graphs (CLOACINA-T-1229), no Rust packages, and Python packages only
/// with the `python` feature (CLOACINA-T-1230).
pub(crate) fn reconciler_config(poll_interval_ms: u64) -> ReconcilerConfig {
    ReconcilerConfig {
        reconcile_interval: Duration::from_millis(poll_interval_ms),
        enable_startup_reconciliation: false, // The daemon runs the first pass itself.
        no_computation_graphs: Some(NO_GRAPH_SUPPORT.to_string()),
        no_rust_packages: Some(NO_RUST_PACKAGES.to_string()),
        no_python_packages: (!cfg!(feature = "python")).then(|| NO_PYTHON_FEATURE.to_string()),
        ..ReconcilerConfig::default()
    }
}

/// The registry reconciler of the daemon (CLOACINA-T-1230). It loads into
/// the Runtime of the runner, so the runner runs the tasks of a loaded
/// package. It writes the cron and poll triggers of a package as schedules of
/// the runner. With the `python` feature, the function first attaches the
/// Python runtime to the process.
pub(crate) fn build_reconciler(
    runner: &DefaultRunner,
    registry: Arc<FilesystemWorkflowRegistry>,
    poll_interval_ms: u64,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<RegistryReconciler> {
    // As cloacina-server does at start (CLOACINA-T-0529). Idempotent.
    #[cfg(feature = "python")]
    cloacina_python::install();
    let mut reconciler =
        RegistryReconciler::new(registry, reconciler_config(poll_interval_ms), shutdown_rx)
            .context("Failed to create RegistryReconciler")?
            .with_runtime(runner.runtime())
            // CLOACINA-T-1224: the reactor subscriptions packaged workflows
            // declare go to the daemon's database.
            .with_subscription_registrar(Arc::new(
                cloacina::runner::DalReactorSubscriptionRegistrar::new(runner.database().clone()),
            ));
    reconciler.set_cron_registrar(runner.cron_registrar());
    Ok(reconciler)
}

/// Handle a reconcile result: log the changes and failures, and register
/// the triggers.
pub(crate) async fn handle_reconcile(
    runner: &DefaultRunner,
    registry: &Arc<FilesystemWorkflowRegistry>,
    result: &ReconcileResult,
    label: &str,
) {
    if result.has_changes() {
        info!(
            "{}: {} loaded, {} unloaded",
            label,
            result.packages_loaded.len(),
            result.packages_unloaded.len()
        );
        register_triggers_from_reconcile(runner, registry, result).await;
    }
    if result.has_failures() {
        for (id, err) in &result.packages_failed {
            warn!("Package {} failed: {}", id, err);
        }
    }
}

/// The handle that replaces the log filter of the daemon (CLOACINA-T-1204).
type FilterHandle = tracing_subscriber::reload::Handle<EnvFilter, tracing_subscriber::Registry>;

/// Make the logs directory and start the logs of the daemon: JSON to a daily
/// file in `logs_dir`, and text to stderr.
///
/// The filter comes from `--verbose` and `RUST_LOG` only. The daemon reads
/// config.toml later and replaces the filter through the handle, so that
/// `daemon.log_level` applies (CLOACINA-T-1204). With `log_retention_days`
/// 0, the appender removes no old file (CLOACINA-T-0592). Keep the guard
/// until the daemon stops: when it drops, the file writer stops.
fn init_logging(
    logs_dir: &Path,
    verbose: bool,
    rust_log: Option<&str>,
    log_retention_days: u64,
) -> Result<(FilterHandle, tracing_appender::non_blocking::WorkerGuard)> {
    std::fs::create_dir_all(logs_dir)
        .with_context(|| format!("Failed to create logs dir: {}", logs_dir.display()))?;

    let (filter, filter_handle) = tracing_subscriber::reload::Layer::new(log_filter(
        verbose,
        rust_log,
        &DaemonSection::default(),
    )?);

    let mut log_builder = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("cloacina")
        .filename_suffix("log");
    if log_retention_days > 0 {
        log_builder = log_builder.max_log_files(log_retention_days as usize);
    }
    let file_appender = log_builder.build(logs_dir).with_context(|| {
        format!(
            "Failed to build rolling log appender in {}",
            logs_dir.display()
        )
    })?;
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer().with_writer(std::io::stderr))
        .with(fmt::layer().json().with_writer(non_blocking))
        .init();
    Ok((filter_handle, guard))
}

/// Rename the database files of the daemons before CLOACINA-T-0912 to the
/// current names, so that their state stays.
///
/// Those daemons added `?mode=rwc&_journal_mode=WAL` to the URL, and the
/// bytes went into the file name on disk. The function renames the database
/// and its WAL files, when the file with the current name does not exist.
fn migrate_legacy_db_files(home: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let legacy = home.join(format!("cloacina.db?mode=rwc&_journal_mode=WAL{suffix}"));
        let clean = home.join(format!("cloacina.db{suffix}"));
        if legacy.exists() && !clean.exists() {
            match std::fs::rename(&legacy, &clean) {
                Ok(()) => info!("migrated legacy database file to {}", clean.display()),
                Err(e) => warn!(
                    "could not migrate legacy database file {}: {}",
                    legacy.display(),
                    e
                ),
            }
        }
    }
}

/// Log the summary of a daemon that runs: its home, its watch directories,
/// its database and its poll interval.
// Cognitive complexity 71 (limit 25), 1 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
fn log_running(home: &Path, watch_dirs: &[PathBuf], db_path: &Path, poll_interval_ms: u64) {
    info!("");
    info!("Daemon is running.");
    info!("  Home:       {}", home.display());
    info!(
        "  Watching:   {}",
        watch_dirs
            .iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    info!("  Database:   {}", db_path.display());
    info!("  Poll:       {}ms", poll_interval_ms);
    info!("");
    info!("Drop .cloacina packages into the watch directories to load them.");
    info!("Press Ctrl+C to shut down.");
    info!("");
}

/// The parts of the daemon that a reconcile pass uses.
struct Reconciles<'a> {
    reconciler: &'a RegistryReconciler,
    runner: &'a DefaultRunner,
    registry: &'a Arc<FilesystemWorkflowRegistry>,
    health_state: &'a super::health_socket::SharedDaemonState,
}

impl Reconciles<'_> {
    /// The first reconcile pass. It logs the counts, records the pass in the
    /// health state and registers the triggers. A failure goes to the log.
    // Cognitive complexity 26 (limit 25), 5 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn initial(&self) {
        info!("Running initial reconciliation...");
        match self.reconciler.reconcile().await {
            Ok(result) => {
                info!(
                    "Initial reconciliation: {} loaded, {} unloaded, {} failed",
                    result.packages_loaded.len(),
                    result.packages_unloaded.len(),
                    result.packages_failed.len()
                );
                self.health_state
                    .set_packages_loaded(result.packages_loaded.len());
                self.health_state
                    .set_last_reconciliation(chrono::Utc::now())
                    .await;
                register_triggers_from_reconcile(self.runner, self.registry, &result).await;
            }
            Err(e) => {
                warn!("Initial reconciliation failed: {}", e);
            }
        }
    }

    /// One reconcile pass of the event loop. It records the pass in the
    /// health state and handles the result. `label` names the pass in the
    /// log; a failure logs `<label> failed`.
    async fn run(&self, label: &str) {
        match self.reconciler.reconcile().await {
            Ok(result) => {
                self.health_state
                    .set_packages_loaded(result.packages_loaded.len());
                self.health_state
                    .set_last_reconciliation(chrono::Utc::now())
                    .await;
                handle_reconcile(self.runner, self.registry, &result, label).await;
            }
            Err(e) => {
                error!("{} failed: {}", label, e);
            }
        }
    }
}

/// What the daemon needs to reload config.toml on SIGHUP: the paths, the
/// watcher and the watch directories that it watches now.
struct Reload<'a> {
    config_path: &'a Path,
    packages_dir: &'a Path,
    cli_dirs: &'a [PathBuf],
    watcher: PackageWatcher,
    current: Vec<PathBuf>,
}

impl Reload<'_> {
    /// Read config.toml again, and apply its watch directories to the
    /// watcher.
    ///
    /// When the file does not parse, it logs the error and returns false:
    /// the daemon keeps its settings and runs on (CLOACINA-T-1205).
    fn reload(&mut self) -> bool {
        let new_config = match CloacinaConfig::load(self.config_path) {
            Ok(config) => config,
            Err(e) => {
                error!("Configuration not reloaded: {e:#}");
                return false;
            }
        };
        let new_watch_dirs = collect_watch_dirs(
            self.packages_dir,
            self.cli_dirs,
            &new_config.resolve_watch_dirs(),
        );
        apply_watch_dir_changes(&mut self.watcher, &self.current, &new_watch_dirs);
        self.current = new_watch_dirs;
        true
    }
}

/// The event loop of the daemon. It reconciles on a change in a watch
/// directory and on each tick of the poll interval, and reloads config.toml
/// on SIGHUP. It returns on SIGINT or SIGTERM.
// Cognitive complexity 66 (limit 25), 10 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn event_loop(
    reconciles: &Reconciles<'_>,
    reload: &mut Reload<'_>,
    reconcile_rx: &mut tokio::sync::mpsc::Receiver<super::watcher::ReconcileSignal>,
    poll_interval_ms: u64,
) -> Result<()> {
    // 10. Set up signal handlers
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("Failed to register SIGTERM handler")?;
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .context("Failed to register SIGHUP handler")?;

    // 11. Event loop: react to filesystem changes or periodic reconciliation
    let poll_interval = Duration::from_millis(poll_interval_ms);
    let mut periodic = tokio::time::interval(poll_interval);
    periodic.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            // Filesystem watcher detected a change
            Some(_signal) = reconcile_rx.recv() => {
                debug!("Filesystem change detected — reconciling");
                reconciles.run("Reconciliation").await;
            }

            // Periodic reconciliation as a fallback
            _ = periodic.tick() => {
                debug!("Periodic reconciliation tick");
                reconciles.run("Periodic reconciliation").await;
            }

            // SIGINT (Ctrl+C)
            _ = tokio::signal::ctrl_c() => {
                info!("");
                info!("Received SIGINT — shutting down...");
                return Ok(());
            }

            // SIGTERM
            _ = sigterm.recv() => {
                info!("Received SIGTERM — shutting down...");
                return Ok(());
            }

            // SIGHUP — reload configuration
            _ = sighup.recv() => {
                info!("Received SIGHUP — reloading configuration...");
                if !reload.reload() {
                    continue;
                }

                // Trigger reconciliation to pick up packages in new dirs
                info!("Triggering reconciliation after config reload...");
                reconciles.run("Post-reload reconciliation").await;

                info!("Configuration reload complete.");
            }
        }
    }
}

/// Stop the runner: wait until the in-flight workflows end, for
/// `shutdown_timeout` at most. A second Ctrl+C ends the process at once,
/// with exit code 1.
// Cognitive complexity 49 (limit 25), 7 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn drain_runner(runner: &DefaultRunner, shutdown_timeout: Duration) {
    info!(
        "Draining in-flight workflows (timeout: {}s)...",
        shutdown_timeout.as_secs()
    );
    info!("Press Ctrl+C again to force exit immediately.");

    tokio::select! {
        result = runner.shutdown() => {
            match result {
                Ok(()) => info!("All workflows drained successfully."),
                Err(e) => error!("Runner shutdown error: {}", e),
            }
        }
        _ = tokio::time::sleep(shutdown_timeout) => {
            error!("Shutdown timed out after {}s — forcing exit.", shutdown_timeout.as_secs());
        }
        _ = tokio::signal::ctrl_c() => {
            warn!("Second SIGINT received — forcing immediate exit.");
            std::process::exit(1);
        }
    }
}

/// Run the daemon.
///
/// This is the main entry point of `cloacinactl daemon`. It does these
/// steps:
/// 1. Make the `~/.cloacina/` home directory.
/// 2. Make the SQLite database.
/// 3. Make the `DefaultRunner`.
/// 4. Make the `FilesystemWorkflowRegistry` for all watch directories.
/// 5. Start the `RegistryReconciler` (first scan and background loop).
/// 6. Wait until Ctrl+C.
// Cognitive complexity 47 (limit 25), 5 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn run(
    home: PathBuf,
    watch_dirs: Vec<PathBuf>,
    poll_interval_flag: Option<u64>,
    verbose: bool,
    log_retention_days: u64,
) -> Result<()> {
    // 1. Initialize home directory and logging
    std::fs::create_dir_all(&home)
        .with_context(|| format!("Failed to create daemon home: {}", home.display()))?;

    let logs_dir = home.join("logs");
    let rust_log = std::env::var("RUST_LOG").ok();
    let (filter_handle, _guard) =
        init_logging(&logs_dir, verbose, rust_log.as_deref(), log_retention_days)?;

    info!("Daemon home: {}", home.display());
    info!("Logging to: {}", logs_dir.display());

    let packages_dir = home.join("packages");
    std::fs::create_dir_all(&packages_dir)
        .with_context(|| format!("Failed to create packages dir: {}", packages_dir.display()))?;

    // 2. Load config file (if exists) — needed for runner and watcher settings
    let config_path = home.join("config.toml");
    let config = CloacinaConfig::load(&config_path)?;
    let daemon_cfg = &config.daemon;

    // CLOACINA-T-1204: the `[daemon]` keys of config.toml apply; the flags
    // and `RUST_LOG` win over them.
    filter_handle
        .reload(log_filter(verbose, rust_log.as_deref(), daemon_cfg)?)
        .context("Failed to set the log level")?;
    let poll_interval_ms = resolve_poll_interval_ms(poll_interval_flag, daemon_cfg);

    // Collect all watch directories (default + CLI + config)
    let all_watch_dirs =
        collect_watch_dirs(&packages_dir, &watch_dirs, &config.resolve_watch_dirs());

    info!(
        "Watch directories: {:?}",
        all_watch_dirs
            .iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>()
    );

    // 3. Create/open SQLite database
    let db_path = home.join("cloacina.db");
    migrate_legacy_db_files(&home);
    let db_url = format!("sqlite://{}", db_path.display());
    info!("Database: {}", db_path.display());

    // 4. Create DefaultRunner with SQLite backend and configured poll intervals
    let runner_config = runner_config(daemon_cfg, poll_interval_ms)?;

    let runner = DefaultRunner::with_config(&db_url, runner_config)
        .await
        .context("Failed to create DefaultRunner")?;
    info!("DefaultRunner initialized with SQLite backend");

    // 5. Start health socket and pulse
    let health_state = Arc::new(super::health_socket::SharedDaemonState::new());
    let (health_shutdown_tx, health_shutdown_rx) = watch::channel(false);

    let socket_path = home.join("daemon.sock");
    let health_socket_handle = tokio::spawn(super::health_socket::run_health_socket(
        socket_path,
        runner.dal().clone(),
        health_state.clone(),
        "sqlite".to_string(),
        health_shutdown_rx.clone(),
    ));

    let health_pulse_handle = tokio::spawn(super::health_socket::run_health_pulse(
        runner.dal().clone(),
        health_state.clone(),
        "sqlite".to_string(),
        Duration::from_secs(60),
        health_shutdown_rx,
    ));

    // 6. Create FilesystemWorkflowRegistry
    let registry = Arc::new(FilesystemWorkflowRegistry::new(all_watch_dirs.clone()));
    let registry_for_triggers = registry.clone();

    // 6. Create shutdown channel
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);

    // 7. Create RegistryReconciler (we drive it manually, not via its built-in loop)
    let reconciler = build_reconciler(&runner, registry, poll_interval_ms, shutdown_rx)?;
    let reconciles = Reconciles {
        reconciler: &reconciler,
        runner: &runner,
        registry: &registry_for_triggers,
        health_state: &health_state,
    };

    // 8. Perform initial reconciliation
    reconciles.initial().await;

    // 9. Start filesystem watcher
    let debounce = Duration::from_millis(daemon_cfg.watcher_debounce_ms);
    let (watcher, mut reconcile_rx) =
        PackageWatcher::new(&all_watch_dirs, debounce).context("Failed to start file watcher")?;

    log_running(&home, &all_watch_dirs, &db_path, poll_interval_ms);

    // Track current watch dirs for diffing on reload
    let mut reload = Reload {
        config_path: &config_path,
        packages_dir: &packages_dir,
        cli_dirs: &watch_dirs,
        watcher,
        current: all_watch_dirs.clone(),
    };
    event_loop(
        &reconciles,
        &mut reload,
        &mut reconcile_rx,
        poll_interval_ms,
    )
    .await?;

    // Stop health socket and pulse
    let _ = health_shutdown_tx.send(true);
    health_socket_handle.abort();
    health_pulse_handle.abort();

    // Graceful shutdown with timeout and force-exit on second signal
    drain_runner(&runner, Duration::from_secs(daemon_cfg.shutdown_timeout_s)).await;

    info!("Daemon shutdown complete.");
    Ok(())
}

/// After a reconcile loads new packages, register their triggers with the
/// trigger scheduler. Then the scheduler polls them, and they make
/// TriggerSchedule rows in the database.
// Cognitive complexity 60 (limit 25), 18 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn register_triggers_from_reconcile(
    runner: &DefaultRunner,
    registry: &Arc<FilesystemWorkflowRegistry>,
    result: &ReconcileResult,
) {
    use cloacina::registry::traits::WorkflowRegistry;

    if result.packages_loaded.is_empty() {
        return;
    }

    let scheduler = match runner.unified_scheduler().await {
        Some(s) => s,
        None => {
            debug!("Unified scheduler not available — skipping trigger registration");
            return;
        }
    };

    // For each newly loaded package, check if it has triggers in its manifest
    let workflows = match registry.list_workflows().await {
        Ok(w) => w,
        Err(e) => {
            warn!("Failed to list workflows for trigger registration: {}", e);
            return;
        }
    };

    for package_id in &result.packages_loaded {
        // Find the workflow metadata for this package
        let metadata = match workflows.iter().find(|w| w.id == *package_id) {
            Some(m) => m,
            None => continue,
        };

        // Pull the loaded package's compiled cdylib bytes so we can call
        // `get_trigger_metadata` over FFI. Python packages have no cdylib;
        // their triggers register through the import-time path.
        let loaded = match registry
            .get_workflow(&metadata.package_name, &metadata.version)
            .await
        {
            Ok(Some(l)) => l,
            _ => continue,
        };
        let library_data = match &loaded.compiled_data {
            Some(bytes) => bytes,
            None => continue,
        };

        // CLOACINA-T-0553 / COLLIERY-I-0101: read trigger metadata from the cdylib's
        // `get_trigger_metadata` FFI method (CLOACINA-T-0552 made this real).
        // Cron-shaped entries route to the cron scheduler (already
        // registered by the reconciler at load time); non-cron entries
        // route to the polling scheduler here.
        let trigger_metadata = match load_trigger_metadata(library_data) {
            Ok(m) => m,
            Err(e) => {
                debug!(
                    "Failed to extract trigger metadata for {}: {}",
                    metadata.package_name, e
                );
                continue;
            }
        };

        if trigger_metadata.is_empty() {
            continue;
        }

        // If every trigger is cron-shaped, the reconciler already handled
        // them via `CronWorkflowRegistrar`. Skip the per-entry walk.
        if trigger_metadata.iter().all(|t| t.cron_expression.is_some()) {
            continue;
        }

        for trigger in &trigger_metadata {
            if trigger.cron_expression.is_some() {
                // Cron trigger registration moved into the reconciler
                // via `CronWorkflowRegistrar` (CLOACINA-T-0553 follow-up). The
                // DefaultRunner injects a `DalCronRegistrar` at startup,
                // so the schedule was already created by the time this
                // post-reconcile hook fires. Skip to avoid double-
                // registration.
                continue;
            }
            // Custom-poll trigger — register against the cron-style
            // scheduler so it polls on its declared interval. The
            // `runtime.get_trigger` lookup succeeds for both in-process
            // triggers (compiled in) and packaged cdylib triggers (the
            // reconciler's `step_load_custom_triggers` registers an
            // FfiTriggerImpl per declared trigger via the FFI bridge).
            match runner.runtime().get_trigger(&trigger.name) {
                Some(t) => match scheduler.register_trigger(t.as_ref(), &trigger.name).await {
                    Ok(_) => {
                        info!(
                            "Registered trigger schedule from package {}: '{}' (poll: {})",
                            metadata.package_name, trigger.name, trigger.poll_interval
                        );
                    }
                    Err(e) => {
                        warn!(
                            "Failed to register trigger schedule for '{}' in package {}: {}",
                            trigger.name, metadata.package_name, e
                        );
                    }
                },
                None => {
                    warn!(
                        "Trigger '{}' declared in FFI metadata for package {} but no Trigger \
                         impl found in runtime — was the cdylib loaded?",
                        trigger.name, metadata.package_name
                    );
                }
            }
        }
    }
}

/// CLOACINA-T-0553: load a fidius cdylib and call `get_trigger_metadata` (method
/// index 5). The hook of the daemon that registers triggers after a load
/// uses it.
fn load_trigger_metadata(
    library_data: &[u8],
) -> Result<Vec<cloacina_workflow_plugin::TriggerPackageMetadata>, String> {
    let library_extension = if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    };
    let temp_dir = tempfile::TempDir::new().map_err(|e| format!("temp dir: {}", e))?;
    let temp_path = temp_dir.path().join(format!(
        "trigger_{}.{}",
        uuid::Uuid::new_v4(),
        library_extension
    ));
    std::fs::write(&temp_path, library_data).map_err(|e| format!("write dylib: {}", e))?;

    let loaded = cloacina::registry::loader::load_native_library(&temp_path)
        .map_err(|e| format!("load dylib: {}", e))?;
    let plugin = loaded
        .plugins
        .into_iter()
        .next()
        .ok_or_else(|| "no plugins in library".to_string())?;
    let handle =
        fidius_host::PluginHandle::from_loaded(plugin).map_err(|e| format!("load dylib: {e}"))?;

    cloacina::computation_graph::packaging_bridge::call_get_trigger_metadata(&handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn collect_watch_dirs_deduplicates() {
        let pkg = PathBuf::from("/home/user/.cloacina/packages");
        let cli = vec![PathBuf::from("/extra/dir1"), PathBuf::from("/extra/dir2")];
        let config = vec![
            PathBuf::from("/extra/dir2"), // duplicate of CLI
            PathBuf::from("/config/dir3"),
        ];

        let result = collect_watch_dirs(&pkg, &cli, &config);
        assert_eq!(
            result,
            vec![
                PathBuf::from("/home/user/.cloacina/packages"),
                PathBuf::from("/extra/dir1"),
                PathBuf::from("/extra/dir2"),
                PathBuf::from("/config/dir3"),
            ]
        );
    }

    #[test]
    fn collect_watch_dirs_packages_dir_always_first() {
        let pkg = PathBuf::from("/packages");
        let cli = vec![PathBuf::from("/packages")]; // same as packages_dir
        let config = vec![];

        let result = collect_watch_dirs(&pkg, &cli, &config);
        // packages_dir should appear only once
        assert_eq!(result, vec![PathBuf::from("/packages")]);
    }

    #[test]
    fn collect_watch_dirs_empty_sources() {
        let pkg = PathBuf::from("/packages");
        let result = collect_watch_dirs(&pkg, &[], &[]);
        assert_eq!(result, vec![PathBuf::from("/packages")]);
    }

    // CLOACINA-T-1204: the daemon keys of config.toml take effect, and the
    // flags win over them.
    fn daemon_section_from_file(toml: &str) -> DaemonSection {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, toml).unwrap();
        // The file is parsed as `CloacinaConfig::load` parses it.
        toml::from_str::<CloacinaConfig>(&std::fs::read_to_string(&path).unwrap())
            .unwrap()
            .daemon
    }

    const DAEMON_KEYS: &str =
        "[daemon]\npoll_interval_ms = 1234\nlog_level = \"warn\"\ncron_lost_threshold_min = 42\n";

    #[test]
    fn the_daemon_uses_poll_interval_ms_of_the_config_file() {
        let daemon_cfg = daemon_section_from_file(DAEMON_KEYS);
        let poll_interval_ms = resolve_poll_interval_ms(None, &daemon_cfg);
        assert_eq!(poll_interval_ms, 1234);
        let runner = runner_config(&daemon_cfg, poll_interval_ms).unwrap();
        assert_eq!(runner.cron_poll_interval(), Duration::from_millis(1234));

        // The flag wins over the key.
        assert_eq!(resolve_poll_interval_ms(Some(250), &daemon_cfg), 250);
        // No key, no flag: 500.
        let defaults = daemon_section_from_file("");
        assert_eq!(resolve_poll_interval_ms(None, &defaults), 500);
    }

    #[test]
    fn the_daemon_uses_cron_lost_threshold_min_of_the_config_file() {
        let daemon_cfg = daemon_section_from_file(DAEMON_KEYS);
        let runner = runner_config(&daemon_cfg, 500).unwrap();
        assert_eq!(runner.cron_lost_threshold_minutes(), 42);

        let defaults = daemon_section_from_file("");
        let runner = runner_config(&defaults, 500).unwrap();
        assert_eq!(runner.cron_lost_threshold_minutes(), 10);
    }

    #[test]
    fn a_cron_lost_threshold_min_too_large_is_refused() {
        let daemon_cfg =
            daemon_section_from_file("[daemon]\ncron_lost_threshold_min = 4294967296\n");
        let err = runner_config(&daemon_cfg, 500).expect_err("refused");
        assert!(
            format!("{err:#}").contains("cron_lost_threshold_min"),
            "{err:#}"
        );
    }

    #[test]
    fn the_daemon_uses_log_level_of_the_config_file() {
        let daemon_cfg = daemon_section_from_file(DAEMON_KEYS);
        assert_eq!(
            log_filter(false, None, &daemon_cfg).unwrap().to_string(),
            "warn"
        );
        // `RUST_LOG` wins over the key, and `--verbose` wins over both.
        assert_eq!(
            log_filter(false, Some("error"), &daemon_cfg)
                .unwrap()
                .to_string(),
            "error"
        );
        assert_eq!(
            log_filter(true, Some("error"), &daemon_cfg)
                .unwrap()
                .to_string(),
            "debug"
        );
        // A module of cloacina whose code is in cloacina-storage.
        assert_eq!(
            log_filter(false, Some("error,cloacina::dal=debug"), &daemon_cfg)
                .unwrap()
                .to_string(),
            cloacina::logging::env_filter("error,cloacina::dal=debug")
                .unwrap()
                .to_string()
        );
        // No key: info.
        let defaults = daemon_section_from_file("");
        assert_eq!(
            log_filter(false, None, &defaults).unwrap().to_string(),
            "info"
        );
    }

    // CLOACINA-T-1229: the daemon refuses a graph package, with the reason
    // that it has no graph support.
    #[tokio::test]
    async fn the_daemon_refuses_a_graph_package_with_the_no_graph_message() {
        let watch_dir = tempfile::TempDir::new().unwrap();
        let src = tempfile::TempDir::new().unwrap();
        let pkg = src.path().join("pygraph");
        std::fs::create_dir_all(pkg.join("workflow/pygraph")).unwrap();
        // The manifest of `cloacinactl package new --kind graph`, as
        // `package pack` resolves it.
        std::fs::write(
            pkg.join("package.toml"),
            "[package]\nname = \"pygraph\"\nversion = \"0.1.0\"\n\
             interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
             extension = \"cloacina\"\n\n[metadata]\nlanguage = \"python\"\n\
             graph_name = \"pygraph\"\nentry_module = \"pygraph.graph\"\n",
        )
        .unwrap();
        std::fs::write(pkg.join("workflow/pygraph/__init__.py"), "").unwrap();
        std::fs::write(pkg.join("workflow/pygraph/graph.py"), "import cloaca\n").unwrap();
        fidius_core::package::pack_package(&pkg, Some(&watch_dir.path().join("pygraph.cloacina")))
            .unwrap();

        let registry = Arc::new(FilesystemWorkflowRegistry::new(vec![
            watch_dir.path().to_path_buf(),
        ]));
        let (_tx, rx) = watch::channel(false);
        let reconciler = RegistryReconciler::new(registry, reconciler_config(500), rx).unwrap();
        let result = reconciler.reconcile().await.unwrap();

        assert_eq!(
            result.packages_failed.len(),
            1,
            "{:?}",
            result.packages_failed
        );
        let message = &result.packages_failed[0].1;
        assert!(
            message.contains("declares the computation graph 'pygraph'"),
            "{message}"
        );
        assert!(
            message.contains("cloacinactl daemon has no computation graph support"),
            "{message}"
        );
    }

    // CLOACINA-T-1230: the daemon's reconciler, as `run` makes it, over a
    // watch directory with packages from `package new` + `package pack`.
    struct DaemonUnderTest {
        _home: tempfile::TempDir,
        watch_dir: tempfile::TempDir,
        runner: DefaultRunner,
    }

    impl DaemonUnderTest {
        async fn new() -> Self {
            let home = tempfile::TempDir::new().unwrap();
            let db_url = format!("sqlite://{}", home.path().join("cloacina.db").display());
            let config = runner_config(&DaemonSection::default(), 500).unwrap();
            let runner = DefaultRunner::with_config(&db_url, config).await.unwrap();
            Self {
                _home: home,
                watch_dir: tempfile::TempDir::new().unwrap(),
                runner,
            }
        }

        /// `cloacinactl package new <name> --lang <lang> --kind <kind>`,
        /// then `package pack` into the watch directory.
        async fn add_package(
            &self,
            name: &str,
            lang: crate::nouns::package::new::ScaffoldLang,
            kind: crate::nouns::package::new::ScaffoldKind,
        ) {
            let src = tempfile::TempDir::new().unwrap();
            let dir = src.path().join(name);
            crate::nouns::package::new::run(name, lang, kind, Some(&dir)).unwrap();
            let out = self.watch_dir.path().join(format!("{name}.cloacina"));
            crate::nouns::package::pack::pack_to(
                &dir,
                Some(&out),
                None,
                crate::nouns::package::pack::RecordSource::FromGit,
            )
            .await
            .unwrap();
        }

        fn reconciler(&self) -> RegistryReconciler {
            let registry = Arc::new(FilesystemWorkflowRegistry::new(vec![
                self.watch_dir.path().to_path_buf(),
            ]));
            let (_tx, rx) = watch::channel(false);
            build_reconciler(&self.runner, registry, 500, rx).unwrap()
        }
    }

    #[tokio::test]
    async fn the_daemon_refuses_a_rust_package_with_one_message() {
        use crate::nouns::package::new::{ScaffoldKind, ScaffoldLang};
        let daemon = DaemonUnderTest::new().await;
        daemon
            .add_package("rswf", ScaffoldLang::Rust, ScaffoldKind::Workflow)
            .await;
        let reconciler = daemon.reconciler();

        let first = reconciler.reconcile().await.unwrap();
        assert_eq!(
            first.packages_failed.len(),
            1,
            "{:?}",
            first.packages_failed
        );
        let message = &first.packages_failed[0].1;
        assert!(
            message.contains("package rswf v0.1.0 is refused: it is a Rust package"),
            "{message}"
        );
        assert!(
            message.contains("cloacinactl daemon runs only Python packages"),
            "{message}"
        );
        // Once: the next pass does not try it again.
        let second = reconciler.reconcile().await.unwrap();
        assert!(
            second.packages_failed.is_empty(),
            "{:?}",
            second.packages_failed
        );
        daemon.runner.shutdown().await.unwrap();
    }

    // A multi-thread runtime, as the daemon's. Before CLOACINA-T-1230 the
    // load failed (no Python runtime); with the runtime attached but task
    // versions recorded, the run waited forever on a package row the
    // filesystem registry does not keep.
    #[cfg(feature = "python")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_python_workflow_package_runs_to_completed_from_the_watch_directory() {
        use crate::nouns::package::new::{ScaffoldKind, ScaffoldLang};
        use cloacina::executor::WorkflowExecutor;
        let daemon = DaemonUnderTest::new().await;
        daemon
            .add_package("pycron", ScaffoldLang::Python, ScaffoldKind::Cron)
            .await;
        let reconciler = daemon.reconciler();

        let result = reconciler.reconcile().await.unwrap();
        assert!(
            result.packages_failed.is_empty(),
            "{:?}",
            result.packages_failed
        );
        assert_eq!(result.packages_loaded.len(), 1);

        // The cron trigger of the package is a schedule of the runner.
        let schedules = daemon
            .runner
            .list_cron_schedules(false, 10, 0)
            .await
            .unwrap();
        assert_eq!(schedules.len(), 1, "{schedules:?}");

        // The runner runs the loaded workflow to Completed.
        let run = tokio::time::timeout(
            Duration::from_secs(60),
            daemon.runner.execute("pycron", cloacina::Context::new()),
        )
        .await
        .expect("the run ends within 60 s")
        .unwrap();
        assert!(
            matches!(run.status, cloacina::WorkflowStatus::Completed),
            "{run:?}"
        );
        daemon.runner.shutdown().await.unwrap();
    }

    #[cfg(not(feature = "python"))]
    #[tokio::test]
    async fn without_the_python_feature_the_daemon_refuses_a_python_package() {
        use crate::nouns::package::new::{ScaffoldKind, ScaffoldLang};
        let daemon = DaemonUnderTest::new().await;
        daemon
            .add_package("pywf", ScaffoldLang::Python, ScaffoldKind::Workflow)
            .await;
        let result = daemon.reconciler().reconcile().await.unwrap();
        assert_eq!(
            result.packages_failed.len(),
            1,
            "{:?}",
            result.packages_failed
        );
        let message = &result.packages_failed[0].1;
        assert!(
            message.contains(
                "it is a Python package, and this cloacinactl is built without the `python` feature"
            ),
            "{message}"
        );
        daemon.runner.shutdown().await.unwrap();
    }

    #[test]
    fn collect_watch_dirs_preserves_order() {
        let pkg = PathBuf::from("/pkg");
        let cli = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let config = vec![PathBuf::from("/c")];

        let result = collect_watch_dirs(&pkg, &cli, &config);
        assert_eq!(
            result,
            vec![
                PathBuf::from("/pkg"),
                PathBuf::from("/a"),
                PathBuf::from("/b"),
                PathBuf::from("/c"),
            ]
        );
    }
}
