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

//! The settings of the agent, and what the agent makes of them at start.
//!
//! The binary reads the flags and the environment (see `main.rs`) and gives
//! the values to the library as a [`Config`]. The functions of this module
//! check the totals and choose how the agent holds its workers.

use std::time::Duration;

use anyhow::{Result, bail};
use tracing::info;

use crate::{memory, worker};

/// The settings of one agent process. Each field has the value of the flag
/// or the environment variable of the same name (`reference/agent-flags.md`).
#[derive(Debug, Clone)]
pub struct Config {
    /// The base URL of the server.
    pub server: String,
    /// A PEM file of CA certificates for an `https://` server (`--ca-file`).
    pub ca_file: Option<std::path::PathBuf>,
    /// The API key of the agent, for REST and for the ticket of the socket.
    pub api_key: String,
    /// The agent id that the caller chose. With none, the server gives one.
    pub agent_id: Option<String>,
    /// The most work packets that the agent runs at the same time.
    pub max_concurrency: u32,
    /// The seconds that the work of the agent gets to end after a SIGTERM.
    pub drain_seconds: u64,
    /// The capability tags that the agent sends at registration.
    pub capabilities: Vec<String>,
    /// The pool of the agent (`--pool`).
    pub pool: Option<String>,
    /// The total CPU of the agent, a Kubernetes quantity (`--cpu`).
    pub cpu: Option<String>,
    /// The total memory of the agent, a Kubernetes quantity (`--memory`).
    pub memory: Option<String>,
    /// The share of its memory that the agent keeps (`--reserved-memory`).
    pub reserved_memory: String,
    /// The address-space ceiling of a worker, as a multiple of its memory
    /// limit (`--task-address-space-factor`).
    pub task_address_space_factor: u64,
    /// The most idle warm workers (`--warm-workers`).
    pub warm_workers: Option<usize>,
    /// The seconds that a warm worker can stay idle.
    pub warm_worker_idle_seconds: u64,
    /// The jobs after which the agent replaces a worker.
    pub warm_worker_max_jobs: u32,
    /// The share of the memory limit, in percent, that a warm worker can hold
    /// after a job.
    pub warm_worker_max_memory_percent: u64,
    /// Whether the agent masks the secrets of a task in the task's output.
    pub task_output_masking: bool,
    /// The target triple that the agent gives in place of its own.
    pub target_triple_override: Option<String>,
    /// The directory of the artifact cache (`--cache-dir`).
    pub cache_dir: Option<std::path::PathBuf>,
    /// The largest size that a package archive can unpack to, in bytes.
    pub max_unpacked_bytes: u64,
    /// The format of the log lines of the agent.
    pub log_format: cloacina::task_logs::LogFormat,
    /// A PEM file of CA certificates for the HTTPS calls of WASM plugins
    /// (`--extra-ca-bundle`).
    pub extra_ca_bundle: Option<std::path::PathBuf>,
}

/// The totals the agent reports at registration (CLOACINA-T-1027): CPU in
/// millicores and memory in bytes, from `--cpu` and `--memory`. A flag that
/// is missing or empty (an env var with no value) reports none. A value that
/// is not a Kubernetes quantity above zero stops the agent at start.
pub(crate) fn agent_totals(
    cpu: Option<&str>,
    memory: Option<&str>,
) -> Result<(Option<u64>, Option<u64>)> {
    fn set(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|v| !v.is_empty())
    }
    let cpu_millis = set(cpu)
        .map(cloacina::fleet::parse_cpu_millis)
        .transpose()
        .map_err(|e| anyhow::anyhow!("--cpu / CLOACINA_AGENT_CPU: {e}"))?;
    let memory_bytes = set(memory)
        .map(cloacina::fleet::parse_memory_bytes)
        .transpose()
        .map_err(|e| anyhow::anyhow!("--memory / CLOACINA_AGENT_MEMORY: {e}"))?;
    Ok((cpu_millis, memory_bytes))
}

/// The agent's own share of its memory, from `--reserved-memory`
/// (CLOACINA-T-1028): a Kubernetes quantity, or `0` for none.
pub(crate) fn reserved_memory(raw: &str) -> Result<u64> {
    let raw = raw.trim();
    if raw.is_empty() || raw == "0" {
        return Ok(0);
    }
    cloacina::fleet::parse_memory_bytes(raw)
        .map_err(|e| anyhow::anyhow!("--reserved-memory / CLOACINA_AGENT_RESERVED_MEMORY: {e}"))
}

/// What the agent offers to tasks: its memory less its own share. An agent
/// whose share is all of its memory cannot run a task and does not start.
pub(crate) fn offered_memory(total: Option<u64>, reserved: u64) -> Result<Option<u64>> {
    match total {
        None => Ok(None),
        Some(total) if total > reserved => Ok(Some(total - reserved)),
        Some(total) => bail!(
            "the agent's memory ({}) is not above its own share ({}): raise --memory / \
             CLOACINA_AGENT_MEMORY or lower --reserved-memory / CLOACINA_AGENT_RESERVED_MEMORY",
            memory::format_bytes(total),
            memory::format_bytes(reserved)
        ),
    }
}

/// Chooses how this agent holds its workers (CLOACINA-T-1028), and says it in
/// the log one time.
pub(crate) fn worker_settings_from(
    config: &Config,
    cache_dir: &std::path::Path,
) -> Result<worker::WorkerSettings> {
    let (_, memory_flag) = agent_totals(config.cpu.as_deref(), config.memory.as_deref())?;
    let reserved = reserved_memory(&config.reserved_memory)?;
    offered_memory(memory_flag, reserved)?;
    let agent_memory = memory::AgentMemory::detect(memory_flag);
    // The task limits come from `--memory`, or from the agent's own cgroup
    // when the flag is not given. A cgroup limit at or under the agent's own
    // share leaves nothing to divide: no default limit then.
    let offered = agent_memory
        .total()
        .and_then(|total| total.checked_sub(reserved))
        .filter(|offered| *offered > 0);
    let default_memory_limit = worker::default_memory_share(offered, config.max_concurrency);
    let child_cgroups = memory::probe_child_cgroup();
    let warm = warm_config(config);
    info!(
        warm_workers = warm.max_idle,
        warm_worker_idle_s = warm.idle_timeout.as_secs(),
        warm_worker_max_jobs = warm.max_jobs,
        warm_worker_max_memory_percent = warm.max_memory_percent,
        "warm workers"
    );
    info!(
        agent_memory = ?agent_memory.total().map(memory::format_bytes),
        reserved = %memory::format_bytes(reserved),
        default_task_memory_limit = ?default_memory_limit.map(memory::format_bytes),
        memory_check_interval_ms = memory::CHECK_INTERVAL.as_millis() as u64,
        address_space_factor = config.task_address_space_factor,
        child_cgroups = %match &child_cgroups {
            Ok(()) => "can be created (not used: the watchdog holds the limits)".to_string(),
            Err(why) => format!("cannot be created ({why}); the watchdog holds the limits"),
        },
        "tasks run in worker processes"
    );
    // CLOACINA-T-1398: a worker loads WASM plugins too. It keeps the agent's
    // environment, but the bundle may have come from the flag: its path goes
    // by name.
    let env = cloacina::registry::loader::extra_ca::child_env_value()
        .map(|path| {
            vec![(
                cloacina::registry::loader::extra_ca::EXTRA_CA_BUNDLE_ENV.to_string(),
                path.to_string_lossy().into_owned(),
            )]
        })
        .unwrap_or_default();
    Ok(worker::WorkerSettings {
        env,
        watchdog: memory::Watchdog::new(agent_memory),
        default_memory_limit,
        address_space_factor: config.task_address_space_factor,
        log_format: config.log_format,
        max_unpacked_bytes: config.max_unpacked_bytes,
        warm: worker::WarmPool::new(warm),
        mask_task_output: config.task_output_masking,
        // Agents on one host can share a cache directory: each has its own
        // worker directories.
        ..worker::WorkerSettings::unlimited(cache_dir.join(format!("work-{}", std::process::id())))
    })
}

/// How this agent keeps warm workers (CLOACINA-T-1126), from its flags.
pub(crate) fn warm_config(config: &Config) -> worker::WarmConfig {
    worker::WarmConfig {
        max_idle: config
            .warm_workers
            .unwrap_or(config.max_concurrency.max(1) as usize),
        idle_timeout: Duration::from_secs(config.warm_worker_idle_seconds),
        max_jobs: config.warm_worker_max_jobs,
        max_memory_percent: config.warm_worker_max_memory_percent,
    }
}

#[cfg(test)]
impl Config {
    /// The settings that the flags give with no flag but `--server`.
    pub(crate) fn for_test(server: &str) -> Self {
        Self {
            server: server.to_string(),
            ca_file: None,
            api_key: String::new(),
            agent_id: None,
            max_concurrency: 4,
            drain_seconds: crate::drain::DEFAULT_DRAIN_SECONDS,
            capabilities: Vec::new(),
            pool: None,
            cpu: None,
            memory: None,
            reserved_memory: cloacina::fleet::DEFAULT_AGENT_RESERVED_MEMORY.to_string(),
            task_address_space_factor: worker::DEFAULT_ADDRESS_SPACE_FACTOR,
            warm_workers: None,
            warm_worker_idle_seconds: worker::DEFAULT_WARM_IDLE_SECONDS,
            warm_worker_max_jobs: worker::DEFAULT_WARM_MAX_JOBS,
            warm_worker_max_memory_percent: worker::DEFAULT_WARM_MAX_MEMORY_PERCENT,
            task_output_masking: true,
            target_triple_override: None,
            cache_dir: None,
            max_unpacked_bytes:
                cloacina::cloacina_workflow_plugin::unpack_limit::DEFAULT_MAX_UNPACKED_BYTES,
            log_format: cloacina::task_logs::LogFormat::Text,
            extra_ca_bundle: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::tempdir;

    fn defaults() -> Config {
        Config::for_test("http://server.invalid")
    }

    // CLOACINA-T-1027: the totals an agent reports come from `--cpu` and
    // `--memory` (or their env vars), in the Kubernetes forms.
    #[test]
    fn agent_totals_are_read_from_the_flags() {
        assert_eq!(
            agent_totals(Some("4"), Some("32Gi")).unwrap(),
            (Some(4000), Some(32 << 30))
        );
        assert_eq!(
            agent_totals(Some("500m"), Some("512Mi")).unwrap(),
            (Some(500), Some(512 << 20))
        );
        // The managed Deployment and a hand start can give one and not the other.
        assert_eq!(
            agent_totals(None, Some("1Gi")).unwrap(),
            (None, Some(1 << 30))
        );
        assert_eq!(
            agent_totals(Some("8"), Some("64Gi")).unwrap(),
            (Some(8000), Some(64u64 << 30))
        );
    }

    #[test]
    fn an_agent_with_no_totals_reports_none() {
        assert_eq!(agent_totals(None, None).unwrap(), (None, None));
        // An env var set to nothing is "not set".
        assert_eq!(agent_totals(Some(""), Some("  ")).unwrap(), (None, None));
    }

    #[test]
    fn a_bad_total_stops_the_agent_and_names_the_flag() {
        let err = agent_totals(Some("lots"), None).unwrap_err().to_string();
        assert!(err.contains("--cpu"), "{err}");
        let err = agent_totals(None, Some("32GB")).unwrap_err().to_string();
        assert!(err.contains("--memory"), "{err}");
        let err = agent_totals(Some("0"), None).unwrap_err().to_string();
        assert!(err.contains("zero"), "{err}");
    }

    // ── CLOACINA-T-1028: worker processes, limits, cancel ────────────────

    /// What the agent offers to tasks is its memory less its own share.
    #[test]
    fn the_agent_offers_its_memory_less_its_own_share() {
        let reserved = reserved_memory("128Mi").unwrap();
        assert_eq!(reserved, 128 << 20);
        assert_eq!(
            offered_memory(Some(32 << 30), reserved).unwrap(),
            Some((32u64 << 30) - (128 << 20))
        );
        assert_eq!(offered_memory(None, reserved).unwrap(), None);
        // `0` keeps nothing back.
        assert_eq!(reserved_memory("0").unwrap(), 0);
        assert_eq!(offered_memory(Some(1 << 30), 0).unwrap(), Some(1 << 30));
        // The default of the flag is the shared default.
        assert_eq!(
            reserved_memory(&defaults().reserved_memory).unwrap(),
            cloacina::fleet::DEFAULT_AGENT_RESERVED_MEMORY_BYTES
        );
    }

    #[test]
    fn an_agent_with_no_memory_left_for_tasks_does_not_start() {
        let err = offered_memory(Some(100 << 20), 128 << 20)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--reserved-memory"), "{err}");
        assert!(err.contains("100Mi") && err.contains("128Mi"), "{err}");
        let err = reserved_memory("lots").unwrap_err().to_string();
        assert!(err.contains("--reserved-memory"), "{err}");
    }

    /// The agent's settings give a task with no request its share: the
    /// offered memory over the slots.
    #[test]
    fn worker_settings_give_a_task_with_no_request_its_share() {
        let config = Config {
            memory: Some("1Gi".into()),
            reserved_memory: "224Mi".into(),
            max_concurrency: 4,
            task_address_space_factor: 0,
            ..defaults()
        };
        let settings = worker_settings_from(&config, &tempdir()).unwrap();
        // 1Gi less 224Mi is 800Mi; over 4 slots, 200Mi. On a host whose own
        // cgroup has a lower limit than 1Gi the share is smaller.
        let share = settings.default_memory_limit.expect("a share");
        assert!(share <= 200 << 20, "{share}");
        assert_eq!(settings.address_space_factor, 0);
        assert_eq!(settings.args, vec![worker::WORKER_ARG.to_string()]);

        let bad = Config {
            memory: Some("64Mi".into()),
            ..defaults()
        };
        assert!(worker_settings_from(&bad, &tempdir()).is_err());
    }

    /// CLOACINA-T-1398: with `--extra-ca-bundle`, the workers get its path in
    /// `CLOACINA_EXTRA_CA_BUNDLE`, and a worker reads it at its first job. The
    /// agent refuses a file that it cannot use, and names its path.
    #[test]
    fn the_workers_get_the_path_of_the_extra_ca_bundle() {
        use cloacina::registry::loader::extra_ca;
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let dir = tempdir();
        let bad = dir.join("bad.pem");
        std::fs::write(&bad, "not a certificate\n").unwrap();
        let err = extra_ca::install_from_path(Some(&bad))
            .unwrap_err()
            .to_string();
        assert!(err.contains(&bad.display().to_string()), "{err}");

        // The test CA of `tls.rs`.
        let pem = "-----BEGIN CERTIFICATE-----
MIIBnjCCAUOgAwIBAgIUfkN4aMUrFO/E3cPa88tW88sGLOowCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTAgFw0yNjExMjcyMjE0NTJaGA8y
MTI2MTEwMzIyMTQ1MlowGzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTBZMBMG
ByqGSM49AgEGCCqGSM49AwEHA0IABHHbKpLz77G7Cjfz7F1sBYKpuCOPB/5fNK7C
bVQqSW6+g1Ouo2wGounO4qQEq/rqOgNZrag/e0nwHgjeBO7nOSWjYzBhMB0GA1Ud
DgQWBBQPVObDqyll4COcSgfZmwPmdwW1CTAfBgNVHSMEGDAWgBQPVObDqyll4COc
SgfZmwPmdwW1CTAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBBjAKBggq
hkjOPQQDAgNJADBGAiEA4lKn+iviOItlhJz8LxsxoJQIbtikQP40kSpjCiaUu28C
IQC0jrq7JYgeR4eO19kvpDf+Yo4jlOqxrdgy91fR5Z/v1w==
-----END CERTIFICATE-----
";
        let good = dir.join("ca-bundle.pem");
        std::fs::write(&good, pem).unwrap();
        extra_ca::install_from_path(Some(&good)).unwrap();
        let settings = worker_settings_from(&defaults(), &dir).unwrap();
        assert_eq!(
            settings.env,
            vec![(
                extra_ca::EXTRA_CA_BUNDLE_ENV.to_string(),
                good.to_string_lossy().into_owned()
            )]
        );
    }

    #[test]
    fn warm_workers_default_to_the_slots_and_zero_turns_them_off() {
        let warm = warm_config(&Config {
            max_concurrency: 6,
            ..defaults()
        });
        assert_eq!(warm.max_idle, 6);
        assert_eq!(warm.idle_timeout, Duration::from_secs(60));
        assert_eq!(warm.max_jobs, 100);
        assert_eq!(warm.max_memory_percent, 50);
        let off = warm_config(&Config {
            warm_workers: Some(0),
            ..defaults()
        });
        assert_eq!(off.max_idle, 0);
        let set = warm_config(&Config {
            warm_workers: Some(2),
            warm_worker_idle_seconds: 5,
            warm_worker_max_jobs: 10,
            warm_worker_max_memory_percent: 75,
            ..defaults()
        });
        assert_eq!(
            (
                set.max_idle,
                set.idle_timeout,
                set.max_jobs,
                set.max_memory_percent
            ),
            (2, Duration::from_secs(5), 10, 75)
        );
    }
}
