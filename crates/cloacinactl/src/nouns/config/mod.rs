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

//! The configuration file of cloacinactl.
//!
//! This module reads and writes `~/.cloacina/config.toml`. It gives:
//! - `DaemonConfig`, the settings of the daemon.
//! - The CLI subcommands `config get`, `config set` and `config list`.
//! - The lookup of values for the commands that need them, such as
//!   `database_url`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tracing::info;

/// The structure of the full configuration file.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CloacinaConfig {
    /// The database URL of the commands that need it (admin, `server start`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) database_url: Option<String>,

    /// The named server profile that a command uses when it gets no
    /// `--profile` flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_profile: Option<String>,

    /// The named profiles, keyed by name. `--profile <NAME>` or
    /// `default_profile` selects one.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) profiles: BTreeMap<String, Profile>,

    /// Daemon-specific settings.
    pub(crate) daemon: DaemonSection,

    /// The settings of the compiler service.
    pub(crate) compiler: CompilerSection,

    /// The settings of the watch directories.
    pub(crate) watch: WatchSection,

    /// `cloacina-server` settings.
    pub(crate) server: ServerSection,
}

/// A named server profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    /// The base URL of the `cloacina-server` to use.
    pub(crate) server: String,
    /// The API key: a raw literal, `env:VAR`, or `file:PATH`. Version 1 refuses
    /// `keyring:NAME`.
    pub(crate) api_key: String,
    /// The tenant of the commands that act on a tenant, when they get no
    /// `--tenant` (CLOACINA-T-1243). When not set, it is `public`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tenant: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct DaemonSection {
    /// The poll interval of the cron scheduler, in milliseconds.
    pub(crate) poll_interval_ms: u64,
    /// The log level (trace, debug, info, warn, error).
    pub(crate) log_level: String,
    /// The time limit of a graceful shutdown, in seconds.
    pub(crate) shutdown_timeout_s: u64,
    /// The debounce interval of the filesystem watcher, in milliseconds.
    pub(crate) watcher_debounce_ms: u64,
    /// The base poll interval of the trigger scheduler, in milliseconds.
    pub(crate) trigger_poll_interval_ms: u64,
    /// The maximum number of missed fire times that one claim of a `run_all`
    /// cron schedule takes. `None` uses the runner default, 100. It is a batch
    /// size, not a limit: the fires past it stay due, and the next pass takes
    /// them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cron_max_catchup: Option<u64>,
    /// The interval of the cron recovery check, in seconds.
    pub(crate) cron_recovery_interval_s: u64,
    /// The age after which the cron recovery counts a task as lost, in
    /// minutes.
    pub(crate) cron_lost_threshold_min: u64,
}

impl Default for DaemonSection {
    fn default() -> Self {
        Self {
            poll_interval_ms: 500,
            log_level: "info".to_string(),
            shutdown_timeout_s: 30,
            watcher_debounce_ms: 500,
            trigger_poll_interval_ms: 1000,
            cron_max_catchup: None, // None = the runner default (100 per claim)
            cron_recovery_interval_s: 300,
            cron_lost_threshold_min: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CompilerSection {
    /// The local status and health address of the compiler, for example
    /// `127.0.0.1:9000`. `cloacinactl compiler status` and `health` also use it as
    /// the probe URL.
    pub(crate) local_addr: String,

    // CLOACINA-T-1106: settings that `cloacinactl compiler start` forwards to
    // `cloacina-compiler`. A key that is not set is not forwarded, and the
    // compiler uses its own default. The flag or env var of the same setting
    // wins over the key.
    /// The largest size, in bytes, to which a package archive can unpack
    /// (`--max-unpacked-bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_unpacked_bytes: Option<u64>,
    /// The platforms for the vendored Python dependencies, as `<arch>-<os>`
    /// (`--python-platform`). When empty, `compiler start` does not pass it.
    pub(crate) python_platforms: Vec<String>,
    /// The Python version for the vendored dependencies, as `major.minor`
    /// (`--python-version`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) python_version: Option<String>,
    /// The package index of the wheels. `compiler start` gives it to the
    /// compiler as the env var `CLOACINA_COMPILER_PYTHON_INDEX_URL`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) python_index_url: Option<String>,
    /// A folder of wheel files (`--python-wheel-dir`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) python_wheel_dir: Option<String>,
    /// The cache folder of `uv` (`--python-uv-cache-dir`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) python_uv_cache_dir: Option<String>,
    /// `true`: vendor with no network (`--python-offline`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) python_offline: Option<bool>,
    /// The `uv` program (`--uv`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) uv: Option<String>,

    // CLOACINA-T-1124: the other compiler settings, forwarded the same way.
    /// Build only the packages of this tenant (`--tenant-schema`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tenant_schema: Option<String>,
    /// Run as a per-target compiler for this triple (`--build-target`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) build_target: Option<String>,
    /// With `build_target`: build only this package (`--build-target-package`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) build_target_package: Option<String>,
    /// The cargo flags to add to the default list (`--cargo-flag`). When empty,
    /// `compiler start` does not pass it.
    pub(crate) cargo_flags: Vec<String>,
    /// The full cargo flag list, in place of the defaults
    /// (`--cargo-flags-replace`). When empty, `compiler start` does not pass it.
    /// Do not use it with `cargo_flags`.
    pub(crate) cargo_flags_replace: Vec<String>,
    /// A shared cargo target folder for package builds (`--cargo-target-dir`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cargo_target_dir: Option<String>,
    /// The `CARGO_HOME` of the cargo build: a vendored cargo home
    /// (`--vendor-dir`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) vendor_dir: Option<String>,
    /// Development only: a local cloacina checkout, to which the builds point
    /// their crates (`--dev-workspace`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dev_workspace: Option<String>,
    /// The folders of the compiler's machine from which a package can use a
    /// provider or a crate by an absolute path (`--allow-local-path`). When
    /// empty, `compiler start` does not pass it.
    pub(crate) allow_local_paths: Vec<String>,
    /// The `RLIMIT_CPU` of the cargo build, in CPU seconds
    /// (`--build-rlimit-cpu`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) build_rlimit_cpu: Option<u64>,
    /// `RLIMIT_AS` of the cargo build: bytes, or a size with `K`, `M` or `G`
    /// (`--build-rlimit-mem`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) build_rlimit_mem: Option<String>,
    /// `RLIMIT_NOFILE` of the cargo build (`--build-rlimit-files`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) build_rlimit_files: Option<u64>,
    /// `RLIMIT_NPROC` of the cargo build (`--build-rlimit-procs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) build_rlimit_procs: Option<u64>,
    /// The number of daily log files to keep. `0` keeps all
    /// (`--log-retention-days`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) log_retention_days: Option<u64>,
    /// A PEM file of extra CA certificates for WASM plugins' `wasi:http`
    /// (`--extra-ca-bundle`, CLOACINA-T-1398).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) extra_ca_bundle: Option<String>,
    /// `true`: build only signed packages (`--require-signatures`,
    /// CLOACINA-T-1781).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) require_signatures: Option<bool>,
    /// The verification org of the server (`--verification-org-id`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verification_org_id: Option<String>,
    /// The file with the builder key (`--builder-key-file`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) builder_key_file: Option<String>,
}

impl Default for CompilerSection {
    fn default() -> Self {
        Self {
            local_addr: "127.0.0.1:9000".to_string(),
            max_unpacked_bytes: None,
            python_platforms: Vec::new(),
            python_version: None,
            python_index_url: None,
            python_wheel_dir: None,
            python_uv_cache_dir: None,
            python_offline: None,
            uv: None,
            tenant_schema: None,
            build_target: None,
            build_target_package: None,
            cargo_flags: Vec::new(),
            cargo_flags_replace: Vec::new(),
            cargo_target_dir: None,
            vendor_dir: None,
            dev_workspace: None,
            allow_local_paths: Vec::new(),
            build_rlimit_cpu: None,
            build_rlimit_mem: None,
            build_rlimit_files: None,
            build_rlimit_procs: None,
            log_retention_days: None,
            extra_ca_bundle: None,
            require_signatures: None,
            verification_org_id: None,
            builder_key_file: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WatchSection {
    pub(crate) directories: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ServerSection {
    /// The executor of each task (CLOACINA-T-0640). `"fleet"` sends the task to
    /// the agent fleet. `"default"` runs it on the in-process thread executor,
    /// and needs `single_trust` (CLOACINA-T-1075). When not set, `server start`
    /// does not pass it. Then the server uses `fleet`, or `default` with single
    /// trust. `cloacinactl server start` passes it as `--default-executor`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_executor: Option<String>,

    /// Single trust (CLOACINA-T-1075): the server trusts each tenant as much as
    /// itself. `server start` passes `true` as `--single-trust`. Then the server
    /// loads packages in its own process and allows the in-process executor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) single_trust: Option<bool>,

    // The settings below (CLOACINA-T-1039) have no default here: a key that
    // is not set is not forwarded, and `cloacina-server` uses its own default.
    // `cloacinactl server start` forwards a key that is set, unless the flag
    // or the env var of the same setting is given.
    /// The time in seconds that the server waits at start for the database to
    /// accept a connection. `0` means one try (`--database-wait-timeout-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) database_wait_timeout_s: Option<u64>,
    /// The number of days to keep a finished execution. `0` keeps the history
    /// for ever (`--run-history-retention-days`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) run_history_retention_days: Option<u64>,
    /// The time in seconds to keep an acked `delivery_outbox` row. `0` keeps the
    /// rows for ever (`--outbox-acked-retention-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) outbox_acked_retention_s: Option<u64>,
    /// The time in seconds between passes of the retention job
    /// (`--retention-interval-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) retention_interval_s: Option<u64>,
    /// The number of bytes to keep from the end of the output of each fleet
    /// task attempt. `0` keeps none (`--task-output-max-bytes`). CLOACINA-T-1091.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) task_output_max_bytes: Option<u64>,
    /// The number of days to keep the stored output of a task attempt. `0`
    /// keeps it for ever (`--task-output-retention-days`). CLOACINA-T-1091.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) task_output_retention_days: Option<u64>,
    /// The time limit in seconds of a fleet task that sets none, and of a
    /// graph traversal on the fleet (`--fleet-task-timeout-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fleet_task_timeout_s: Option<u64>,
    /// The longest time limit in seconds that a fleet task can get
    /// (`--fleet-task-timeout-max-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fleet_task_timeout_max_s: Option<u64>,
    /// The URL of the alert webhook (`CLOACINA_ALERT_WEBHOOK_URL`). The signing
    /// secret has no key here. Only the env var `CLOACINA_ALERT_WEBHOOK_SECRET`
    /// sets it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) alert_webhook_url: Option<String>,
    /// The execution outcomes that send an alert: `failed`, `completed`,
    /// `cancelled`, or `all` (`--alert-webhook-events`). When empty,
    /// `server start` does not pass it.
    pub(crate) alert_webhook_events: Vec<String>,
    /// The time in seconds for one alert request (`--alert-webhook-timeout-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) alert_webhook_timeout_s: Option<u64>,
    /// The maximum number of sends of one alert
    /// (`--alert-webhook-max-attempts`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) alert_webhook_max_attempts: Option<u32>,
    /// The public URL of the server, for the links in an alert
    /// (`--public-base-url`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) public_base_url: Option<String>,
    /// The template of the URL of the logs of a task in the log stack
    /// (`--task-log-url-template`, CLOACINA-T-1024).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) task_log_url_template: Option<String>,

    // CLOACINA-T-1106: the other flags of `cloacina-server`. Each key is
    // forwarded as the flag of the same name.
    /// The trusted verification org id (UUID) of the server
    /// (`--verification-org-id`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verification_org_id: Option<String>,
    /// The time in seconds between reconciler passes
    /// (`--reconcile-interval-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reconcile_interval_s: Option<u64>,
    /// The warning limit of the number of per-tenant runners
    /// (`--tenant-runner-cache-size`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tenant_runner_cache_size: Option<usize>,
    /// The time in seconds that a tenant delete waits for running executions
    /// (`--tenant-deletion-drain-timeout-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tenant_deletion_drain_timeout_s: Option<u64>,
    /// The number of daily log files to keep. `0` keeps them all
    /// (`--log-retention-days`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) log_retention_days: Option<u64>,
    /// `text` or `json` (`--log-format`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) log_format: Option<String>,
    /// The heartbeat interval of fleet agents, in seconds
    /// (`--agent-heartbeat-interval-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent_heartbeat_interval_s: Option<u32>,
    /// The number of missed heartbeats after which the server counts an agent
    /// as dead (`--agent-liveness-misses`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent_liveness_misses: Option<u32>,
    /// The time in seconds that each attempt of a fleet task waits for its
    /// package artifact (`--fleet-artifact-fetch-wait-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fleet_artifact_fetch_wait_s: Option<u64>,
    /// The time limit of one poll of a poll trigger on an agent, in seconds
    /// (`--fleet-poll-timeout-s`, CLOACINA-T-1077).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fleet_poll_timeout_s: Option<u64>,
    /// The interval, in seconds, after which queued work gains priority. `0`
    /// turns off the ageing (`--priority-aging-interval-s`, CLOACINA-T-1123).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) priority_aging_interval_s: Option<u64>,
    /// The warning size of a task context, in bytes. `0` turns it off
    /// (`--context-warn-bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) context_warn_bytes: Option<u64>,
    /// The largest size of a task context, in bytes. `0` means no limit
    /// (`--context-max-bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) context_max_bytes: Option<u64>,
    /// The largest value, in bytes, into an accumulator of a reactor on an
    /// agent, and from it to its reactor. `0` means no limit
    /// (`--reactor-value-max-bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reactor_value_max_bytes: Option<u64>,
    /// The warning size of the checkpoint of a reactor on an agent, in bytes.
    /// `0` turns it off (`--reactor-checkpoint-warn-bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reactor_checkpoint_warn_bytes: Option<u64>,
    /// The largest checkpoint of a reactor on an agent, in bytes. `0` means no
    /// limit (`--reactor-checkpoint-max-bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reactor_checkpoint_max_bytes: Option<u64>,
    /// The limit of the queue of a `sequential` reactor on an agent, in bytes.
    /// `0` means no limit (`--reactor-queue-max-bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reactor_queue_max_bytes: Option<u64>,
    /// The CORS allowed origins (`--cors-allowed-origins`). When empty,
    /// `server start` does not pass it.
    pub(crate) cors_allowed_origins: Vec<String>,
    /// The CORS allowed methods (`--cors-allowed-methods`). When empty,
    /// `server start` does not pass it.
    pub(crate) cors_allowed_methods: Vec<String>,
    /// The CORS allowed request headers (`--cors-allowed-headers`). When empty,
    /// `server start` does not pass it.
    pub(crate) cors_allowed_headers: Vec<String>,
    /// The largest package archive that an upload accepts, in bytes
    /// (`--max-package-bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_package_bytes: Option<u64>,
    /// The largest size, in bytes, to which a package archive can unpack
    /// (`--max-unpacked-bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_unpacked_bytes: Option<u64>,
    /// The number of days that an agent key of the Kubernetes actuator stays
    /// valid (`--agent-key-lifetime-days`, CLOACINA-T-1083).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent_key_lifetime_days: Option<u32>,
    /// The number of days left on an agent key when the server replaces it
    /// (`--agent-key-rotate-days`, CLOACINA-T-1083).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent_key_rotate_days: Option<u32>,
    /// A PEM file of extra CA certificates for WASM plugins' `wasi:http`
    /// (`--extra-ca-bundle`, CLOACINA-T-1398).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) extra_ca_bundle: Option<String>,
    /// The tenants file (`--tenants-file`, CLOACINA-T-1515).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tenants_file: Option<String>,
    /// Seconds between two reads of the tenants file
    /// (`--tenants-file-poll-s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tenants_file_poll_s: Option<u64>,
    /// The sign-in tabs of the UI connect page, in order
    /// (`--ui-login-methods`, CLOACINA-T-1522). When empty, `server start`
    /// does not pass it.
    pub(crate) ui_login_methods: Vec<String>,
}

impl CloacinaConfig {
    /// Load the configuration from a TOML file. A file that does not exist
    /// gives the defaults.
    ///
    /// CLOACINA-T-1205: when the file does not read or parse, the function
    /// returns an error that names the file. An unknown key also gives this
    /// error. The TOML error names the key and the line. Before, the defaults
    /// replaced the whole file with a `warn!` that most commands did not show.
    /// Then `config set` wrote the defaults over the file.
    pub(crate) fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let contents = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read config file {}", path.display()))?;
        let config = toml::from_str::<CloacinaConfig>(&contents).map_err(|e| {
            anyhow::anyhow!(
                "config file {}: {}\nFix the file, then run the command again.",
                path.display(),
                e.to_string().trim_end()
            )
        })?;
        info!("Loaded config from {}", path.display());
        Ok(config)
    }

    /// Save the configuration to a TOML file.
    pub(crate) fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create config directory: {}", parent.display())
            })?;
        }
        let contents = toml::to_string_pretty(self).context("Failed to serialize config")?;
        std::fs::write(path, contents)
            .with_context(|| format!("Failed to write config to {}", path.display()))?;
        Ok(())
    }

    /// Resolve the watch directories of the configuration. A leading `~`
    /// becomes the home directory.
    pub(crate) fn resolve_watch_dirs(&self) -> Vec<PathBuf> {
        let home = crate::home_dir().unwrap_or_else(|| PathBuf::from("."));
        self.watch
            .directories
            .iter()
            .map(|d| {
                if let Some(stripped) = d.strip_prefix("~/") {
                    home.join(stripped)
                } else {
                    PathBuf::from(d)
                }
            })
            .collect()
    }

    /// Get a configuration value by its dotted key path, for example
    /// "daemon.poll_interval_ms".
    pub(crate) fn get(&self, key: &str) -> Option<String> {
        // Serialize to toml::Value for dynamic lookup
        let value = toml::Value::try_from(self).ok()?;
        resolve_key(&value, key).map(format_value)
    }

    /// Set a configuration value by its dotted key path.
    pub(crate) fn set(&mut self, key: &str, value: &str) -> Result<()> {
        // Serialize to toml::Value, update, deserialize back
        let mut toml_value =
            toml::Value::try_from(&*self).context("Failed to serialize current config")?;

        set_key(&mut toml_value, key, value)?;

        match toml_value.clone().try_into::<CloacinaConfig>() {
            Ok(config) => *self = config,
            Err(first) => {
                // A key that is not set yet (an optional number such as
                // `server.fleet_task_timeout_s`) has no value to take the
                // type from, so `set_key` stored a string. Try the value as
                // an integer before the change is refused.
                let Ok(n) = value.parse::<i64>() else {
                    return Err(first)
                        .context("Failed to apply config change — invalid value for this key");
                };
                set_typed_key(&mut toml_value, key, toml::Value::Integer(n))?;
                *self = toml_value
                    .try_into()
                    .context("Failed to apply config change — invalid value for this key")?;
            }
        }

        Ok(())
    }

    /// List all key-value pairs of the configuration.
    pub(crate) fn list(&self) -> Vec<(String, String)> {
        let value = match toml::Value::try_from(self) {
            Ok(v) => v,
            Err(_) => return vec![],
        };
        let mut pairs = Vec::new();
        collect_pairs(&value, "", &mut pairs);
        pairs
    }
}

/// Find the value at a dotted key path in a TOML value tree.
fn resolve_key<'a>(value: &'a toml::Value, key: &str) -> Option<&'a toml::Value> {
    let parts: Vec<&str> = key.split('.').collect();
    let mut current = value;
    for part in parts {
        current = current.get(part)?;
    }
    Some(current)
}

/// Set a value at a dotted key path in a TOML value tree.
fn set_key(root: &mut toml::Value, key: &str, value: &str) -> Result<()> {
    let parts: Vec<&str> = key.split('.').collect();
    let mut current = root;

    // Navigate to parent
    for part in &parts[..parts.len() - 1] {
        current = current
            .get_mut(part)
            .with_context(|| format!("Config section '{}' not found", part))?;
    }

    let leaf = parts.last().unwrap();

    // Try to preserve type: if the existing value is an integer, parse as integer, etc.
    let existing = current.get(*leaf);
    let new_value = match existing {
        Some(toml::Value::Integer(_)) => {
            let n: i64 = value
                .parse()
                .with_context(|| format!("'{}' expects an integer, got '{}'", key, value))?;
            toml::Value::Integer(n)
        }
        Some(toml::Value::Boolean(_)) => {
            let b: bool = value.parse().with_context(|| {
                format!("'{}' expects a boolean (true/false), got '{}'", key, value)
            })?;
            toml::Value::Boolean(b)
        }
        Some(toml::Value::Array(_)) => {
            // Comma-separated values for arrays, or single value
            let items: Vec<toml::Value> = value
                .split(',')
                .map(|s| toml::Value::String(s.trim().to_string()))
                .collect();
            toml::Value::Array(items)
        }
        _ => toml::Value::String(value.to_string()),
    };

    if let Some(table) = current.as_table_mut() {
        table.insert(leaf.to_string(), new_value);
    } else {
        anyhow::bail!("Cannot set value on non-table config section");
    }

    Ok(())
}

/// Put `new_value` at a dotted key path, in place of any current value.
fn set_typed_key(root: &mut toml::Value, key: &str, new_value: toml::Value) -> Result<()> {
    let parts: Vec<&str> = key.split('.').collect();
    let mut current = root;
    for part in &parts[..parts.len() - 1] {
        current = current
            .get_mut(part)
            .with_context(|| format!("Config section '{}' not found", part))?;
    }
    match current.as_table_mut() {
        Some(table) => {
            table.insert(parts[parts.len() - 1].to_string(), new_value);
            Ok(())
        }
        None => anyhow::bail!("Cannot set value on non-table config section"),
    }
}

/// Collect all leaf key-value pairs, with their dotted paths.
fn collect_pairs(value: &toml::Value, prefix: &str, pairs: &mut Vec<(String, String)>) {
    match value {
        toml::Value::Table(table) => {
            for (k, v) in table {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{}.{}", prefix, k)
                };
                collect_pairs(v, &key, pairs);
            }
        }
        _ => {
            pairs.push((prefix.to_string(), format_value(value)));
        }
    }
}

/// Format a TOML value to show it.
fn format_value(value: &toml::Value) -> String {
    match value {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(n) => n.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::Array(arr) => {
            let items: Vec<String> = arr.iter().map(format_value).collect();
            format!("[{}]", items.join(", "))
        }
        toml::Value::Table(_) => "<table>".to_string(),
        toml::Value::Datetime(dt) => dt.to_string(),
    }
}

/// Run `cloacinactl config get <key>`.
pub(crate) fn run_get(config_path: &Path, key: &str) -> Result<()> {
    let config = CloacinaConfig::load(config_path)?;
    match config.get(key) {
        Some(value) => {
            println!("{}", value);
            Ok(())
        }
        None => {
            anyhow::bail!("Config key '{}' not found", key);
        }
    }
}

/// Run `cloacinactl config set <key> <value>`.
pub(crate) fn run_set(config_path: &Path, key: &str, value: &str) -> Result<()> {
    let mut config = CloacinaConfig::load(config_path)?;
    config.set(key, value)?;
    config.save(config_path)?;
    println!("{} = {}", key, value);
    Ok(())
}

/// Run `cloacinactl config list`.
pub(crate) fn run_list(config_path: &Path) -> Result<()> {
    let config = CloacinaConfig::load(config_path)?;
    let pairs = config.list();
    if pairs.is_empty() {
        println!("(no configuration set)");
    } else {
        for (key, value) in pairs {
            println!("{} = {}", key, value);
        }
    }
    Ok(())
}

/// Run `cloacinactl config profile set <NAME> <URL> --api-key <K> [--tenant <T>] [--default]`.
pub(crate) fn run_profile_set(
    config_path: &Path,
    name: &str,
    server: &str,
    api_key: &str,
    tenant: Option<&str>,
    default: bool,
) -> Result<()> {
    let mut config = CloacinaConfig::load(config_path)?;
    config.profiles.insert(
        name.to_string(),
        Profile {
            server: server.to_string(),
            api_key: api_key.to_string(),
            tenant: tenant.map(str::to_string),
        },
    );
    if default {
        config.default_profile = Some(name.to_string());
    }
    config.save(config_path)?;
    let marker = if default { " (default)" } else { "" };
    let tenant = tenant.map(|t| format!(", tenant {t}")).unwrap_or_default();
    println!("profile '{name}' set → {server}{tenant}{marker}");
    Ok(())
}

/// Run `cloacinactl config profile list`.
pub(crate) fn run_profile_list(config_path: &Path) -> Result<()> {
    let config = CloacinaConfig::load(config_path)?;
    if config.profiles.is_empty() {
        println!("(no profiles configured)");
        return Ok(());
    }
    let default = config.default_profile.as_deref();
    for (name, profile) in &config.profiles {
        let marker = if Some(name.as_str()) == default {
            "*"
        } else {
            " "
        };
        let redacted = redact_secret(&profile.api_key);
        let tenant = profile.tenant.as_deref().unwrap_or("-");
        println!(
            "{marker} {name:<20} {:<40} {tenant:<20} {redacted}",
            profile.server
        );
    }
    Ok(())
}

/// Run `cloacinactl config profile use <NAME>`.
pub(crate) fn run_profile_use(config_path: &Path, name: &str) -> Result<()> {
    let mut config = CloacinaConfig::load(config_path)?;
    if !config.profiles.contains_key(name) {
        anyhow::bail!("no profile named '{name}'");
    }
    config.default_profile = Some(name.to_string());
    config.save(config_path)?;
    println!("default profile → {name}");
    Ok(())
}

/// Run `cloacinactl config profile delete <NAME>`.
pub(crate) fn run_profile_delete(config_path: &Path, name: &str) -> Result<()> {
    let mut config = CloacinaConfig::load(config_path)?;
    if config.profiles.remove(name).is_none() {
        anyhow::bail!("no profile named '{name}'");
    }
    if config.default_profile.as_deref() == Some(name) {
        config.default_profile = None;
    }
    config.save(config_path)?;
    println!("profile '{name}' deleted");
    Ok(())
}

/// A short, redacted form of a secret, to show it.
///
/// A value with a scheme prefix (`env:`, `file:`, `keyring:`) shows with no
/// change, because it does not hold the secret. A raw literal shows only its
/// first 4 and last 4 characters.
fn redact_secret(raw: &str) -> String {
    if raw.starts_with("env:") || raw.starts_with("file:") || raw.starts_with("keyring:") {
        return raw.to_string();
    }
    if raw.len() <= 8 {
        return "<short>".to_string();
    }
    format!("{}…{}", &raw[..4], &raw[raw.len() - 4..])
}

/// Resolve the database URL from the CLI argument or the configuration
/// file.
pub(crate) fn resolve_database_url(cli_url: Option<&str>, config_path: &Path) -> Result<String> {
    if let Some(url) = cli_url {
        return Ok(url.to_string());
    }

    let config = CloacinaConfig::load(config_path)?;
    config.database_url.ok_or_else(|| {
        anyhow::anyhow!(
            "Database URL is required. Either:\n  \
             - Pass --database-url <URL>\n  \
             - Set DATABASE_URL environment variable\n  \
             - Run: cloacinactl config set database_url <URL>"
        )
    })
}

/// Resolve the default executor of the server from the CLI argument or the
/// configuration file (CLOACINA-T-0640).
///
/// Use config.toml for this setting. An explicit `--default-executor` flag
/// still wins for a one-off run. Clap also reads the flag from the
/// `CLOACINA_DEFAULT_EXECUTOR` env var. The order is the same as for
/// `resolve_database_url`. First the explicit argument, then
/// `[server].default_executor`, else no value. With no value, the server
/// picks `fleet`, or `default` with single trust (CLOACINA-T-1075).
pub(crate) fn resolve_default_executor(
    cli_value: Option<&str>,
    config_path: &Path,
) -> Result<Option<String>> {
    if let Some(value) = cli_value {
        return Ok(Some(value.to_string()));
    }
    Ok(CloacinaConfig::load(config_path)?.server.default_executor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn config_defaults_are_sensible() {
        let config = CloacinaConfig::default();
        assert!(config.database_url.is_none());
        assert_eq!(config.daemon.poll_interval_ms, 500);
        assert_eq!(config.daemon.log_level, "info");
        assert_eq!(config.daemon.shutdown_timeout_s, 30);
        assert_eq!(config.daemon.watcher_debounce_ms, 500);
        assert_eq!(config.daemon.trigger_poll_interval_ms, 1000);
        assert!(config.daemon.cron_max_catchup.is_none());
        assert_eq!(config.daemon.cron_recovery_interval_s, 300);
        assert_eq!(config.daemon.cron_lost_threshold_min, 10);
        assert!(config.watch.directories.is_empty());
        assert_eq!(config.server.default_executor, None);
        assert_eq!(config.server.single_trust, None);
    }

    #[test]
    fn resolve_default_executor_precedence() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");

        // No config, no CLI → not set: the server decides (CLOACINA-T-1075).
        assert_eq!(resolve_default_executor(None, &path).unwrap(), None);

        // config.toml [server].default_executor is used when no CLI override.
        std::fs::write(&path, "[server]\ndefault_executor = \"fleet\"\n").unwrap();
        assert_eq!(
            resolve_default_executor(None, &path).unwrap().as_deref(),
            Some("fleet")
        );

        // Explicit CLI value wins over config.toml.
        assert_eq!(
            resolve_default_executor(Some("default"), &path)
                .unwrap()
                .as_deref(),
            Some("default")
        );
    }

    #[test]
    fn config_load_missing_file_returns_defaults() {
        let config = CloacinaConfig::load(Path::new("/nonexistent/config.toml")).unwrap();
        assert!(config.database_url.is_none());
        assert_eq!(config.daemon.poll_interval_ms, 500);
    }

    #[test]
    fn config_load_valid_toml() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
database_url = "postgres://localhost/test"

[daemon]
poll_interval_ms = 1000
shutdown_timeout_s = 60

[watch]
directories = ["/extra/dir1", "~/workflows"]
"#,
        )
        .unwrap();

        let config = CloacinaConfig::load(&path).unwrap();
        assert_eq!(
            config.database_url.as_deref(),
            Some("postgres://localhost/test")
        );
        assert_eq!(config.daemon.poll_interval_ms, 1000);
        assert_eq!(config.daemon.shutdown_timeout_s, 60);
        // Unspecified fields should still have defaults
        assert_eq!(config.daemon.log_level, "info");
        assert_eq!(config.watch.directories.len(), 2);
    }

    #[test]
    fn config_load_invalid_toml_is_an_error() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "this is { not valid toml !!!").unwrap();

        // CLOACINA-T-1205: an error that names the file, not the defaults.
        let err = CloacinaConfig::load(&path).expect_err("bad TOML is refused");
        assert!(format!("{err:#}").contains(&path.display().to_string()));

        // A value of the wrong type is refused too.
        std::fs::write(&path, "[daemon]\npoll_interval_ms = \"fast\"\n").unwrap();
        let err = CloacinaConfig::load(&path).expect_err("a wrong type is refused");
        assert!(format!("{err:#}").contains("poll_interval_ms"), "{err:#}");
    }

    // CLOACINA-T-1205: a file with an unknown key stops the command. The
    // message names the file, the key and the line.
    const FILE_WITH_A_TYPO: &str =
        "database_url = \"postgres://localhost/db\"\n\n[server]\nsingle_trus = true\n";

    #[test]
    fn a_config_with_an_unknown_key_stops_the_command_naming_file_key_and_line() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, FILE_WITH_A_TYPO).unwrap();

        let err = run_get(&path, "database_url").expect_err("the file is refused");
        let message = format!("{err:#}");
        assert!(
            message.contains(&path.display().to_string()),
            "names the file: {message}"
        );
        assert!(message.contains("single_trus"), "names the key: {message}");
        assert!(message.contains("line 4"), "names the line: {message}");
    }

    #[test]
    fn config_set_does_not_write_over_a_file_it_could_not_read() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, FILE_WITH_A_TYPO).unwrap();

        assert!(run_set(&path, "daemon.log_level", "debug").is_err());
        assert!(
            run_profile_set(&path, "prod", "https://example.test", "env:KEY", None, true).is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), FILE_WITH_A_TYPO);
    }

    #[test]
    fn config_load_partial_toml_fills_defaults() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "database_url = \"pg://localhost/db\"\n").unwrap();

        let config = CloacinaConfig::load(&path).unwrap();
        assert_eq!(config.database_url.as_deref(), Some("pg://localhost/db"));
        // All daemon fields should be defaults
        assert_eq!(config.daemon.poll_interval_ms, 500);
        assert_eq!(config.daemon.shutdown_timeout_s, 30);
    }

    #[test]
    fn config_resolve_watch_dirs_expands_tilde() {
        let mut config = CloacinaConfig::default();
        config.watch.directories = vec!["~/workflows".to_string(), "/absolute/path".to_string()];

        let dirs = config.resolve_watch_dirs();
        assert_eq!(dirs.len(), 2);
        // First dir should be expanded (not start with ~)
        assert!(!dirs[0].to_str().unwrap().starts_with('~'));
        assert!(dirs[0].to_str().unwrap().ends_with("workflows"));
        // Second dir should be unchanged
        assert_eq!(dirs[1], PathBuf::from("/absolute/path"));
    }

    #[test]
    fn config_resolve_watch_dirs_empty() {
        let config = CloacinaConfig::default();
        assert!(config.resolve_watch_dirs().is_empty());
    }

    #[test]
    fn config_save_and_reload_roundtrip() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");

        let mut config = CloacinaConfig {
            database_url: Some("postgres://test".to_string()),
            ..CloacinaConfig::default()
        };
        config.daemon.poll_interval_ms = 2000;
        config.watch.directories = vec!["/dir1".to_string()];
        config.save(&path).unwrap();

        let reloaded = CloacinaConfig::load(&path).unwrap();
        assert_eq!(reloaded.database_url.as_deref(), Some("postgres://test"));
        assert_eq!(reloaded.daemon.poll_interval_ms, 2000);
        assert_eq!(reloaded.watch.directories, vec!["/dir1".to_string()]);
    }

    #[test]
    fn config_get_dotted_key() {
        let config = CloacinaConfig::default();
        assert_eq!(
            config.get("daemon.poll_interval_ms"),
            Some("500".to_string())
        );
        assert_eq!(config.get("daemon.log_level"), Some("info".to_string()));
        assert!(config.get("nonexistent.key").is_none());
    }

    #[test]
    fn config_set_dotted_key() {
        let mut config = CloacinaConfig::default();
        config.set("daemon.poll_interval_ms", "2000").unwrap();
        assert_eq!(config.daemon.poll_interval_ms, 2000);
    }

    #[test]
    fn server_settings_are_not_set_by_default() {
        let server = CloacinaConfig::default().server;
        assert!(server.database_wait_timeout_s.is_none());
        assert!(server.run_history_retention_days.is_none());
        assert!(server.outbox_acked_retention_s.is_none());
        assert!(server.retention_interval_s.is_none());
        assert!(server.fleet_task_timeout_s.is_none());
        assert!(server.fleet_task_timeout_max_s.is_none());
        assert!(server.alert_webhook_url.is_none());
        assert!(server.alert_webhook_events.is_empty());
        assert!(server.alert_webhook_timeout_s.is_none());
        assert!(server.alert_webhook_max_attempts.is_none());
        assert!(server.public_base_url.is_none());
    }

    #[test]
    fn config_load_server_settings() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[server]
database_wait_timeout_s = 120
run_history_retention_days = 30
outbox_acked_retention_s = 600
retention_interval_s = 60
fleet_task_timeout_s = 900
fleet_task_timeout_max_s = 7200
alert_webhook_url = "https://alerts.example.com/hook"
alert_webhook_events = ["failed", "cancelled"]
alert_webhook_timeout_s = 5
alert_webhook_max_attempts = 3
public_base_url = "https://cloacina.example.com"
"#,
        )
        .unwrap();

        let server = CloacinaConfig::load(&path).unwrap().server;
        assert_eq!(server.database_wait_timeout_s, Some(120));
        // A key that the file does not set keeps its default.
        assert_eq!(server.default_executor, None);
        assert_eq!(server.run_history_retention_days, Some(30));
        assert_eq!(server.outbox_acked_retention_s, Some(600));
        assert_eq!(server.retention_interval_s, Some(60));
        assert_eq!(server.fleet_task_timeout_s, Some(900));
        assert_eq!(server.fleet_task_timeout_max_s, Some(7200));
        assert_eq!(
            server.alert_webhook_url.as_deref(),
            Some("https://alerts.example.com/hook")
        );
        assert_eq!(server.alert_webhook_events, vec!["failed", "cancelled"]);
        assert_eq!(server.alert_webhook_timeout_s, Some(5));
        assert_eq!(server.alert_webhook_max_attempts, Some(3));
        assert_eq!(
            server.public_base_url.as_deref(),
            Some("https://cloacina.example.com")
        );
    }

    #[test]
    fn config_set_server_settings_that_are_not_set_yet() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");

        let mut config = CloacinaConfig::default();
        // An optional number has no value to take the type from.
        config.set("server.fleet_task_timeout_s", "900").unwrap();
        config
            .set("server.run_history_retention_days", "0")
            .unwrap();
        config
            .set(
                "server.alert_webhook_url",
                "https://alerts.example.com/hook",
            )
            .unwrap();
        config
            .set("server.alert_webhook_events", "failed, cancelled")
            .unwrap();
        assert!(
            config
                .set("server.fleet_task_timeout_max_s", "soon")
                .is_err()
        );
        config.save(&path).unwrap();

        let server = CloacinaConfig::load(&path).unwrap().server;
        assert_eq!(server.fleet_task_timeout_s, Some(900));
        assert_eq!(server.run_history_retention_days, Some(0));
        assert_eq!(
            server.alert_webhook_url.as_deref(),
            Some("https://alerts.example.com/hook")
        );
        assert_eq!(server.alert_webhook_events, vec!["failed", "cancelled"]);
        assert!(server.fleet_task_timeout_max_s.is_none());
    }

    /// CLOACINA-T-1243: `profile set` with a tenant stores it. A profile with no
    /// tenant loads with no tenant.
    #[test]
    fn profile_set_stores_the_tenant() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        run_profile_set(&path, "acme", "http://x", "k", Some("acme"), false).unwrap();
        run_profile_set(&path, "ops", "http://x", "k", None, false).unwrap();
        let config = CloacinaConfig::load(&path).unwrap();
        assert_eq!(config.profiles["acme"].tenant.as_deref(), Some("acme"));
        assert_eq!(config.profiles["ops"].tenant, None);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("tenant = \"acme\""), "{text}");
    }

    #[test]
    fn config_list_returns_all_keys() {
        let config = CloacinaConfig::default();
        let pairs = config.list();
        assert!(!pairs.is_empty());
        // Should contain daemon keys
        assert!(pairs.iter().any(|(k, _)| k == "daemon.poll_interval_ms"));
        assert!(pairs.iter().any(|(k, _)| k == "daemon.log_level"));
    }
}
