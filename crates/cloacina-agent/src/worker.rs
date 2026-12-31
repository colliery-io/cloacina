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

//! Worker processes (CLOACINA-T-1028).
//!
//! The agent runs each task in a child process of its own: the agent binary
//! started as `cloacina-agent __worker`. A task that uses too much memory, or
//! crashes, ends its own worker and no other task. The agent can stop a
//! worker: at the task's time limit, at its memory limit, and when the server
//! gave up on the dispatch.
//!
//! What crosses the boundary, all as JSON:
//!
//! - **stdin** (a pipe): one line, the [`WorkerJob`]. It holds the work
//!   packet, the task's secrets as plain values, and the paths of the
//!   package files that the agent fetched. The agent keeps the pipe open.
//!   When the pipe closes, the agent has stopped, and the worker kills its
//!   own process group.
//! - **the result pipe** (its number is in [`RESULT_FD_ENV`]): the worker
//!   writes [`WorkerEvent::Started`] when it has loaded the package. Then it
//!   writes [`WorkerEvent::Done`] with the outcome.
//! - **stdout and stderr** are one pipe that the agent reads
//!   (CLOACINA-T-1091, [`crate::output`]). Each line goes to the agent's log
//!   with the task's ids. The last bytes of a task's attempt go with its
//!   result. After a job, the worker writes the job's end line there.
//!
//! A secret is never in the worker's arguments or environment. The worker
//! has no API key: the agent does every request to the server.
//!
//! A task marked `inline` does not come here: it runs in the agent process.
//!
//! A poll of a poll trigger also runs in a worker (CLOACINA-T-1143). Its job
//! is a [`PollJob`]. It gets the memory share of a task with no request, and
//! the packet's time limit (the `poll_timeout` of the trigger, or `--fleet-poll-timeout-s`).
//!
//! **Warm workers** (CLOACINA-T-1126). After a job, a worker can keep its
//! package loaded and wait for the next job of the same [`WarmKey`]. The key
//! is the kind, package version, tenant, language and memory limit. Each job
//! is a line on stdin and gets its own `started` and `done`. Each job has its
//! own memory limit, time limit and cancel. A kill ends the worker.
//!
//! A task's worker drops the task's call at its time limit. The worker stays
//! warm when the task stopped (CLOACINA-T-1310). If it did not report, the
//! agent kills it [`KILL_GRACE`] later. Between jobs, the agent checks the
//! worker's `TMPDIR`, and empties it when a job wrote there. The agent does
//! not use a worker again when its job changed its environment or left a
//! process that runs.
//!
//! At its job cap, the agent replaces a worker with one that loaded the
//! package in the background (CLOACINA-T-1159). See [`WarmPool`].

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use cloacina::fleet::PollWorkPacket;
use cloacina::task_logs::LogFormat;
use cloacina_fleet_protocol::{AgentOutcome, WorkPacket};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::memory::{AgentMemory, Watchdog};

/// The first argument of the agent binary in worker mode.
pub const WORKER_ARG: &str = "__worker";

/// The variable that tells the worker the number of its result pipe.
pub(crate) const RESULT_FD_ENV: &str = "CLOACINA_AGENT_WORKER_RESULT_FD";

/// How long a worker may take to load its package before the task's clock
/// starts. The worker ends no later than the task's time limit plus this
/// after its start. The server waits 30 s past the time limit for the report.
pub(crate) const LOAD_ALLOWANCE: Duration = Duration::from_secs(20);

/// How long a worker waits for the task's code to stop, after it dropped the
/// task's call at its time limit (CLOACINA-T-1310). A task that awaits stops
/// at once. A task stuck in code that does not await does not stop, and the
/// agent does not use its worker again.
pub(crate) const DROPPED_CALL_WAIT: Duration = Duration::from_secs(1);

/// How long past a task's time limit the agent waits before it kills the
/// worker (CLOACINA-T-1310). The worker drops the task's call at the limit
/// and reports, and its report wins. The kill still comes within the limit
/// plus [`LOAD_ALLOWANCE`] after the job's start (CLOACINA-A-0021).
pub(crate) const KILL_GRACE: Duration = Duration::from_secs(3);

/// The CPU seconds one job may use: its time limit and the load allowance,
/// times the host's CPUs, plus 60 s. A worker that may take more jobs sets
/// it again before each one (CLOACINA-T-1126).
pub(crate) fn cpu_allowance(timeout_seconds: u32) -> u64 {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
    let wall = u64::from(timeout_seconds.max(1)) + LOAD_ALLOWANCE.as_secs();
    wall.saturating_mul(cpus).saturating_add(60)
}

/// The `setrlimit` ceilings of a worker that do not depend on the task.
pub(crate) const WORKER_MAX_OPEN_FILES: u64 = 65_536;
pub(crate) const WORKER_MAX_PROCESSES: u64 = 32_768;
/// Added to the address-space ceiling: a runtime reserves address space it
/// never touches (thread stacks, allocator arenas). A WASM constructor
/// reserves several GiB for each memory, so the room is wide.
pub(crate) const ADDRESS_SPACE_SLACK: u64 = 64 << 30;
/// The default of `--task-address-space-factor`.
pub const DEFAULT_ADDRESS_SPACE_FACTOR: u64 = 8;

/// The package files of one digest, fetched by the agent into its cache.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PreparedPackage {
    pub digest: String,
    /// Rust: the library file.
    pub library: Option<PathBuf>,
    /// Python: the source archive.
    pub source_archive: Option<PathBuf>,
    /// Python: the dependencies the compiler vendored for this platform.
    pub vendored_set: Option<PathBuf>,
    pub providers: Providers,
}

/// The constructor providers that the server packs with a package.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub(crate) enum Providers {
    /// The server has none for the package.
    None,
    /// The agent unpacked them under this directory.
    Staged(PathBuf),
    /// The agent could not fetch or unpack them.
    Failed(String),
}

/// What a worker gets on stdin. It holds the task's secrets as plain values.
/// It has no `Debug`. Do not log it.
#[derive(Serialize, Deserialize)]
pub(crate) struct WorkerJob {
    /// The work packet, with its wrapped secrets taken out.
    pub packet: WorkPacket,
    /// The task's secrets, unwrapped by the agent: name → fields.
    pub secrets: HashMap<String, BTreeMap<String, String>>,
    pub package: PreparedPackage,
    /// Where the worker unpacks a Python package. A worker has a directory of
    /// its own, which the agent removes when the worker has exited.
    pub work_dir: PathBuf,
    /// `text` or `json`: the format of the agent's log lines.
    pub log_format: String,
    pub max_unpacked_bytes: u64,
    /// CLOACINA-T-1091: the line the worker writes on stdout when the job
    /// ends, so the agent knows where the job's output stops. The agent sets
    /// it for each job, to a value that the task cannot know.
    #[serde(default)]
    pub output_end: Option<String>,
    /// Load the package and stop: the replacement of a warm worker at its
    /// job cap (CLOACINA-T-1159). Such a job has no secrets and no data.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub warm_up: bool,
    /// Tests only: what the job does in place of a packaged task.
    #[cfg(test)]
    #[serde(default)]
    pub test_action: Option<tests::TestAction>,
}

/// The job of one poll of a poll trigger (CLOACINA-T-1143). A poll carries
/// no secrets.
#[derive(Serialize, Deserialize)]
pub(crate) struct PollJob {
    pub packet: PollWorkPacket,
    pub package: PreparedPackage,
    /// Where the worker unpacks a Python package, as for a task.
    pub work_dir: PathBuf,
    /// `text` or `json`: the format of the agent's log lines.
    pub log_format: String,
    pub max_unpacked_bytes: u64,
    /// Tests only: what the job does in place of a packaged trigger.
    #[cfg(test)]
    #[serde(default)]
    pub test_action: Option<tests::TestAction>,
}

/// What a worker gets on stdin: one task, one poll, or one reactor.
#[derive(Serialize, Deserialize)]
#[serde(tag = "job", rename_all = "snake_case")]
// One value per worker start, read from stdin: its size does not matter.
#[allow(clippy::large_enum_variant)]
pub(crate) enum WorkerInput {
    Task(WorkerJob),
    Poll(PollJob),
    /// A reactor that runs until its agent stops it (CLOACINA-T-1318).
    Reactor(crate::reactor::ReactorJob),
}

/// What the agent needs to hold a worker to its limits.
struct JobInfo {
    /// The id a cancel names: the dispatch id of a task, the poll id of a
    /// poll, the stop id of a reactor.
    stop_id: Option<String>,
    timeout_seconds: u32,
    /// The memory request. A firing and a poll have none.
    memory_request: Option<u64>,
    /// The task, graph or trigger name, for the log.
    name: String,
    /// "task", "poll" or "reactor", for the error texts.
    noun: &'static str,
    /// The job has no time limit and no CPU limit: a reactor
    /// (CLOACINA-T-1318).
    long_lived: bool,
}

impl WorkerInput {
    fn info(&self) -> JobInfo {
        match self {
            WorkerInput::Task(job) => JobInfo {
                stop_id: job.packet.dispatch_id.clone(),
                timeout_seconds: job.packet.timeout_seconds,
                memory_request: job.packet.memory_bytes,
                name: job.packet.task_name.clone(),
                noun: "task",
                long_lived: false,
            },
            WorkerInput::Poll(job) => JobInfo {
                stop_id: Some(job.packet.poll_id.clone()),
                timeout_seconds: job.packet.timeout_seconds,
                memory_request: None,
                name: job.packet.trigger_name.clone(),
                noun: "poll",
                long_lived: false,
            },
            WorkerInput::Reactor(job) => JobInfo {
                stop_id: Some(job.packet.stop_id()),
                timeout_seconds: 0,
                memory_request: job.packet.memory_bytes,
                name: job.packet.reactor_name.clone(),
                noun: "reactor",
                long_lived: true,
            },
        }
    }

    /// Give the job its own directory and the agent's settings.
    fn set_run(&mut self, work_dir: PathBuf, log_format: String, max_unpacked_bytes: u64) {
        let (dir, format, max) = match self {
            WorkerInput::Task(job) => (
                &mut job.work_dir,
                &mut job.log_format,
                &mut job.max_unpacked_bytes,
            ),
            WorkerInput::Poll(job) => (
                &mut job.work_dir,
                &mut job.log_format,
                &mut job.max_unpacked_bytes,
            ),
            WorkerInput::Reactor(job) => (
                &mut job.work_dir,
                &mut job.log_format,
                &mut job.max_unpacked_bytes,
            ),
        };
        *dir = work_dir;
        *format = log_format;
        *max = max_unpacked_bytes;
    }

    fn max_unpacked_bytes(&self) -> u64 {
        match self {
            WorkerInput::Task(job) => job.max_unpacked_bytes,
            WorkerInput::Poll(job) => job.max_unpacked_bytes,
            WorkerInput::Reactor(job) => job.max_unpacked_bytes,
        }
    }

    fn log_format(&self) -> &str {
        match self {
            WorkerInput::Task(job) => &job.log_format,
            WorkerInput::Poll(job) => &job.log_format,
            WorkerInput::Reactor(job) => &job.log_format,
        }
    }

    /// The end line of the job's output (CLOACINA-T-1091). The agent keeps
    /// the output of a task only.
    fn output_end(&self) -> Option<&str> {
        match self {
            WorkerInput::Task(job) => job.output_end.as_deref(),
            WorkerInput::Poll(_) | WorkerInput::Reactor(_) => None,
        }
    }

    /// A load-only copy of this job (CLOACINA-T-1159), for the worker that
    /// replaces one at its job cap. It has the same package, key and
    /// settings, and no secrets and no data of the job (no task context, no
    /// graph cache). `None` for a poll: the agent retires a poll's worker at
    /// the cap, and the next poll starts a new one, as before. A poll waits
    /// for its interval, not for a hand-over. A poll job can consume what it
    /// reads.
    fn warm_up(&self) -> Option<WorkerInput> {
        Some(match self {
            WorkerInput::Task(job) => {
                let mut packet = job.packet.clone();
                packet.context = serde_json::json!({});
                packet.wrapped_secrets = Vec::new();
                packet.secret_key_id = None;
                // Not the ids of the job it follows: nothing of the load is
                // taken for that job's attempt.
                packet.task_execution_id = String::new();
                packet.dispatch_id = None;
                WorkerInput::Task(WorkerJob {
                    packet,
                    secrets: HashMap::new(),
                    package: job.package.clone(),
                    work_dir: job.work_dir.clone(),
                    log_format: job.log_format.clone(),
                    max_unpacked_bytes: job.max_unpacked_bytes,
                    // No capture: a load-only job has no attempt.
                    output_end: None,
                    warm_up: true,
                    #[cfg(test)]
                    test_action: job.test_action.clone(),
                })
            }
            // A reactor's worker is never a warm worker.
            WorkerInput::Poll(_) | WorkerInput::Reactor(_) => return None,
        })
    }

    /// The jobs a warm worker of this job may take next (CLOACINA-T-1126):
    /// the same kind, package version, tenant, language and memory limit.
    /// A poll's key is of kind `poll` (CLOACINA-T-1143): a poll never takes
    /// the warm worker of a task or a firing of the same build.
    fn warm_key(&self, memory_limit: Option<u64>) -> WarmKey {
        match self {
            WorkerInput::Task(job) => WarmKey {
                kind: "task",
                digest: job.package.digest.clone(),
                // The tenant of the packet, and the tenant of the task's
                // namespace, which the load registers the tasks under.
                tenant: format!(
                    "{}|{}",
                    job.packet.tenant_id.as_deref().unwrap_or(""),
                    cloacina::parse_namespace(&job.packet.task_name)
                        .map(|ns| ns.tenant_id)
                        .unwrap_or_default()
                ),
                language: job.packet.language.clone().unwrap_or_default(),
                memory_limit,
            },
            WorkerInput::Poll(job) => WarmKey {
                kind: "poll",
                digest: job.package.digest.clone(),
                tenant: job.packet.tenant_id.clone().unwrap_or_default(),
                language: job.packet.language.clone().unwrap_or_default(),
                memory_limit,
            },
            // Not used: a reactor's worker is started with no key.
            WorkerInput::Reactor(job) => WarmKey {
                kind: "reactor",
                digest: job.packet.stop_id(),
                tenant: job.packet.tenant_id.clone().unwrap_or_default(),
                language: String::new(),
                memory_limit,
            },
        }
    }
}

/// The jobs that a warm worker waits for (CLOACINA-T-1126). It takes only
/// jobs of an equal key: never a job of another tenant, package or version.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WarmKey {
    kind: &'static str,
    /// The package version: a new version is a new digest.
    digest: String,
    tenant: String,
    language: String,
    /// The address-space ceiling of the worker follows it.
    memory_limit: Option<u64>,
}

/// How an agent keeps warm workers (CLOACINA-T-1126).
#[derive(Clone, Debug)]
pub(crate) struct WarmConfig {
    /// The most idle warm workers the agent keeps. 0: none; each job gets a
    /// new worker and the worker ends with it.
    pub max_idle: usize,
    /// The agent ends a warm worker that is idle for longer.
    pub idle_timeout: Duration,
    /// The agent replaces a worker that has run this many jobs. A new worker
    /// of its key loads the package, then the old one ends (CLOACINA-T-1159).
    pub max_jobs: u32,
    /// The agent ends a worker that holds more than this share of its jobs'
    /// memory limit after a job, in percent.
    pub max_memory_percent: u64,
}

/// The defaults of the agent's flags.
pub const DEFAULT_WARM_IDLE_SECONDS: u64 = 60;
pub const DEFAULT_WARM_MAX_JOBS: u32 = 100;
pub const DEFAULT_WARM_MAX_MEMORY_PERCENT: u64 = 50;

impl WarmConfig {
    /// No warm workers: one worker per job.
    pub(crate) fn off() -> Self {
        Self {
            max_idle: 0,
            idle_timeout: Duration::from_secs(DEFAULT_WARM_IDLE_SECONDS),
            max_jobs: DEFAULT_WARM_MAX_JOBS,
            max_memory_percent: DEFAULT_WARM_MAX_MEMORY_PERCENT,
        }
    }

    fn enabled(&self) -> bool {
        self.max_idle > 0 && self.max_jobs > 1
    }
}

/// The warm workers of an agent and their counts (CLOACINA-T-1126).
pub(crate) struct WarmPool {
    pub(crate) config: WarmConfig,
    #[cfg(unix)]
    idle: std::sync::Mutex<Vec<spawn::Worker>>,
    counts: std::sync::Mutex<cloacina_fleet_protocol::AgentWorkerCounts>,
    sweeper: std::sync::atomic::AtomicBool,
}

impl WarmPool {
    pub(crate) fn new(config: WarmConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            #[cfg(unix)]
            idle: std::sync::Mutex::new(Vec::new()),
            counts: std::sync::Mutex::new(Default::default()),
            sweeper: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn count(&self, change: impl FnOnce(&mut cloacina_fleet_protocol::AgentWorkerCounts)) {
        change(&mut self.counts.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn count_retired(&self, reason: &str) {
        self.count(|c| *c.retired.entry(reason.to_string()).or_default() += 1);
    }

    /// The counts since the last call, for the heartbeat. `None`: nothing
    /// happened.
    pub(crate) fn take_counts(&self) -> Option<cloacina_fleet_protocol::AgentWorkerCounts> {
        let taken = std::mem::take(&mut *self.counts.lock().unwrap_or_else(|e| e.into_inner()));
        (!taken.is_empty()).then_some(taken)
    }

    /// Put back counts the server did not take.
    pub(crate) fn restore_counts(&self, counts: &cloacina_fleet_protocol::AgentWorkerCounts) {
        self.count(|c| c.add(counts));
    }

    /// How many idle warm workers the agent holds.
    #[cfg(all(unix, test))]
    pub(crate) fn idle_len(&self) -> usize {
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// The process ids of the idle warm workers, and their memory now.
    #[cfg(all(unix, test))]
    pub(crate) fn idle_memory(&self) -> Vec<(u32, Option<u64>)> {
        let pids: Vec<u32> = self
            .idle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|w| w.pid())
            .collect();
        let used = crate::memory::worker_memory(&pids);
        pids.into_iter()
            .map(|pid| (pid, used.get(&pid).copied()))
            .collect()
    }
}

/// What a worker writes on its result pipe, one JSON object per line.
#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum WorkerEvent {
    /// The worker loaded the package, and the task starts now.
    Started,
    /// The task ended. `reusable`: the job left the worker as it found it,
    /// with the same environment and no process of its own that runs. So the
    /// worker can take the next job of the same key (CLOACINA-T-1126).
    Done {
        outcome: AgentOutcome,
        #[serde(default)]
        reusable: bool,
    },
    /// A reactor's worker: what the reactor API shows of its reactors
    /// (CLOACINA-T-1321), as the JSON of a `RunnerReport`.
    Status { report: String },
    /// A reactor's worker: what it recorded as metrics since the event
    /// before (CLOACINA-T-1367).
    Metrics {
        delta: cloacina::reactor::metrics_relay::MetricsDelta,
    },
    /// A reactor's worker: all its state at one moment (CLOACINA-T-1318).
    /// `state` is the base64 of a `StateSnapshot`; `version` rises with each
    /// write of the state.
    Checkpoint {
        version: u64,
        state: String,
        /// The firings since the checkpoint before (CLOACINA-T-1319).
        #[serde(default)]
        firings: Vec<cloacina::reactor::state_store::FiringRecord>,
        /// The pushes of the injected events this checkpoint covers
        /// (CLOACINA-T-1320).
        #[serde(default)]
        covered: Vec<i64>,
        /// The worker's name for this checkpoint (CLOACINA-T-1323): the
        /// agent gives it back when the server has stored the checkpoint.
        #[serde(default)]
        mark: u64,
    },
}

/// How a packet ended on the agent.
#[derive(Debug)]
pub(crate) enum PacketEnd {
    /// Report this outcome to the server.
    Report(AgentOutcome),
    /// The server gave up on the dispatch: nothing to report.
    Cancelled,
}

/// How the agent starts and holds its workers. One per agent process; tests
/// make their own.
#[derive(Clone)]
pub(crate) struct WorkerSettings {
    /// The agent binary.
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub watchdog: Arc<Watchdog>,
    /// The memory limit of a task that requests none: its share of the agent.
    pub default_memory_limit: Option<u64>,
    /// The address-space ceiling is the memory limit times this, plus
    /// [`ADDRESS_SPACE_SLACK`]. 0: no ceiling.
    pub address_space_factor: u64,
    pub log_format: LogFormat,
    pub max_unpacked_bytes: u64,
    /// Each worker gets a directory of its own under this one.
    pub work_root: PathBuf,
    /// The warm workers (CLOACINA-T-1126).
    pub warm: Arc<WarmPool>,
    /// CLOACINA-T-1091: replace the exact values of a task's own secrets by
    /// `***` in its output (`--task-output-masking`, on by default).
    pub mask_task_output: bool,
}

impl WorkerSettings {
    /// Workers of this binary with no memory figure: no limit by default, and
    /// no warm workers.
    pub(crate) fn unlimited(work_root: PathBuf) -> Self {
        Self {
            program: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cloacina-agent")),
            args: vec![WORKER_ARG.to_string()],
            env: Vec::new(),
            watchdog: Watchdog::new(AgentMemory::Unknown),
            default_memory_limit: None,
            address_space_factor: DEFAULT_ADDRESS_SPACE_FACTOR,
            log_format: LogFormat::Text,
            max_unpacked_bytes:
                cloacina::cloacina_workflow_plugin::unpack_limit::DEFAULT_MAX_UNPACKED_BYTES,
            work_root,
            warm: WarmPool::new(WarmConfig::off()),
            mask_task_output: true,
        }
    }

    /// The memory limit of a job: its request, or its share of the agent
    /// (CLOACINA-T-1125).
    pub(crate) fn memory_limit_for(&self, request: Option<u64>) -> Option<u64> {
        request.or(self.default_memory_limit)
    }
}

static SETTINGS: OnceLock<Arc<WorkerSettings>> = OnceLock::new();

/// Set the settings of this agent process. The first call wins.
pub(crate) fn install_settings(settings: WorkerSettings) {
    let _ = SETTINGS.set(Arc::new(settings));
}

/// The settings of this agent process.
pub(crate) fn settings() -> Arc<WorkerSettings> {
    SETTINGS
        .get_or_init(|| {
            Arc::new(WorkerSettings::unlimited(
                std::env::temp_dir()
                    .join("cloacina-agent-cache")
                    .join("work"),
            ))
        })
        .clone()
}

/// The share of the agent a task with no memory request gets as its limit:
/// what the agent offers to tasks, divided by its slots.
pub(crate) fn default_memory_share(offered: Option<u64>, max_concurrency: u32) -> Option<u64> {
    offered.map(|bytes| bytes / u64::from(max_concurrency.max(1)))
}

// ────────────────────────────────────────────────────────────────────
// Dispatches in work, and the cancels of the server
// ────────────────────────────────────────────────────────────────────

/// How many cancelled dispatch ids the agent remembers.
const CANCELLED_MEMORY: usize = 4096;

/// The dispatches that run in a worker, and the dispatches the server
/// cancelled lately.
#[derive(Default)]
pub(crate) struct DispatchRegistry {
    running: HashMap<String, oneshot::Sender<()>>,
    cancelled: HashSet<String>,
    cancelled_order: VecDeque<String>,
    /// The dispatches that the agent stopped itself at the end of its drain
    /// (CLOACINA-T-1029). The agent hands their work back to the server.
    handed_back: HashSet<String>,
}

impl DispatchRegistry {
    /// A worker starts for the dispatch. `None`: the server cancelled it
    /// already, so do not start.
    pub(crate) fn begin(&mut self, dispatch_id: &str) -> Option<oneshot::Receiver<()>> {
        if self.cancelled.contains(dispatch_id) {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        self.running.insert(dispatch_id.to_string(), tx);
        Some(rx)
    }

    /// The worker of the dispatch has exited.
    pub(crate) fn end(&mut self, dispatch_id: &str) {
        self.running.remove(dispatch_id);
    }

    /// The server cancelled the dispatch. Returns whether the registry told a
    /// worker to stop. The registry remembers the id in both cases.
    pub(crate) fn cancel(&mut self, dispatch_id: &str) -> bool {
        if self.cancelled.insert(dispatch_id.to_string()) {
            self.cancelled_order.push_back(dispatch_id.to_string());
            while self.cancelled_order.len() > CANCELLED_MEMORY {
                if let Some(old) = self.cancelled_order.pop_front() {
                    self.cancelled.remove(&old);
                }
            }
        }
        match self.running.remove(dispatch_id) {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }

    pub(crate) fn is_cancelled(&self, dispatch_id: &str) -> bool {
        self.cancelled.contains(dispatch_id)
    }

    /// The agent stops: stops each worker that still runs, and remembers that
    /// the agent hands its work back. The server did not cancel it
    /// (CLOACINA-T-1029). Returns how many workers the registry told to stop.
    pub(crate) fn hand_back_all(&mut self) -> usize {
        let ids: Vec<String> = self.running.keys().cloned().collect();
        self.hand_back_ids(&ids)
    }

    /// [`hand_back_all`](Self::hand_back_all) for the dispatches `ids` only.
    pub(crate) fn hand_back_ids(&mut self, ids: &[String]) -> usize {
        let mut stopped = 0;
        for id in ids {
            if let Some(tx) = self.running.remove(id) {
                self.handed_back.insert(id.clone());
                if tx.send(()).is_ok() {
                    stopped += 1;
                }
            }
        }
        stopped
    }

    /// Whether a worker runs for the dispatch now.
    #[cfg(test)]
    pub(crate) fn is_running(&self, dispatch_id: &str) -> bool {
        self.running.contains_key(dispatch_id)
    }

    /// Whether the agent handed this dispatch back; forgets it.
    pub(crate) fn take_handed_back(&mut self, dispatch_id: &str) -> bool {
        self.handed_back.remove(dispatch_id)
    }
}

/// Process-wide, as the push registry is: a cancel can arrive on a later
/// WebSocket session than the packet.
pub(crate) fn dispatch_registry() -> std::sync::MutexGuard<'static, DispatchRegistry> {
    static REGISTRY: OnceLock<std::sync::Mutex<DispatchRegistry>> = OnceLock::new();
    REGISTRY
        .get_or_init(|| std::sync::Mutex::new(DispatchRegistry::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

// ────────────────────────────────────────────────────────────────────
// The agent side: start a worker and hold it
// ────────────────────────────────────────────────────────────────────

/// Runs a job: in this process when the task has the mark `inline`, else in
/// a worker process.
pub(crate) async fn run_here_or_in_worker(job: WorkerJob, settings: &WorkerSettings) -> PacketEnd {
    if job.packet.inline || !cfg!(unix) {
        let limit = Duration::from_secs(u64::from(job.packet.timeout_seconds.max(1)));
        return PacketEnd::Report(crate::jobs::work::run_job(job, Some(limit), || {}).await);
    }
    #[cfg(unix)]
    {
        run_in_worker(WorkerInput::Task(job), settings).await
    }
    #[cfg(not(unix))]
    {
        let _ = settings;
        unreachable!("worker processes need a Unix system")
    }
}

/// Runs a poll of a poll trigger in a worker process (CLOACINA-T-1143). It
/// has the limits of a firing: the agent's default memory share and the
/// packet's time limit. Without worker processes (not Unix), the poll runs
/// in this process.
pub(crate) async fn run_poll_in_worker(job: PollJob, settings: &WorkerSettings) -> PacketEnd {
    if !cfg!(unix) {
        let limit = Duration::from_secs(u64::from(job.packet.timeout_seconds.max(1)));
        return PacketEnd::Report(crate::jobs::poll::run_poll_job(job, Some(limit), || {}).await);
    }
    #[cfg(unix)]
    {
        run_in_worker(WorkerInput::Poll(job), settings).await
    }
    #[cfg(not(unix))]
    {
        let _ = settings;
        unreachable!("worker processes need a Unix system")
    }
}

#[cfg(unix)]
mod spawn {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Stdio;
    use std::time::Instant;

    use cloacina::packaging::build_child::{
        ChildPolicy, ChildRlimits, ChildStep, build_child_command, kill_child_group,
    };
    use cloacina_fleet_protocol::FailureClassification;
    use tokio::io::AsyncWriteExt;
    use tokio::sync::mpsc;
    use tracing::{debug, info, warn};

    use super::*;
    use crate::memory::{StopReason, format_bytes, oom_kill_count};

    /// The `setrlimit` ceilings of one worker.
    pub(crate) fn worker_rlimits(
        memory_limit: Option<u64>,
        timeout_seconds: u32,
        address_space_factor: u64,
    ) -> ChildRlimits {
        ChildRlimits {
            cpu_s: cpu_allowance(timeout_seconds),
            mem_bytes: match memory_limit {
                Some(limit) if address_space_factor > 0 => limit
                    .saturating_mul(address_space_factor)
                    .saturating_add(ADDRESS_SPACE_SLACK),
                _ => u64::MAX,
            },
            files: WORKER_MAX_OPEN_FILES,
            procs: WORKER_MAX_PROCESSES,
        }
    }

    fn failure(classification: FailureClassification, message: String) -> PacketEnd {
        PacketEnd::Report(AgentOutcome::Failure {
            message,
            classification,
            retry_hint: None,
        })
    }

    /// Starts a worker for the job, holds it to its limits, and waits for its
    /// exit. Returns only after the worker process exits and the agent kills
    /// its process group. The caller frees the task's slot after that.
    pub(crate) async fn run_in_worker(
        mut input: WorkerInput,
        settings: &WorkerSettings,
    ) -> PacketEnd {
        let info = input.info();
        let mut cancel = match info.stop_id.as_deref() {
            Some(id) => match dispatch_registry().begin(id) {
                Some(rx) => Some(rx),
                None => return PacketEnd::Cancelled,
            },
            None => None,
        };
        let end = supervise(&mut input, &info, settings, &mut cancel).await;
        if let Some(id) = info.stop_id.as_deref() {
            dispatch_registry().end(id);
        }
        end
    }

    /// A worker process of the agent. With warm workers on, it can take more
    /// than one job of its key, one at a time (CLOACINA-T-1126).
    pub(crate) struct Worker {
        child: tokio::process::Child,
        pid: u32,
        /// The worker reads its jobs here; when it closes, the worker ends.
        stdin: Option<tokio::process::ChildStdin>,
        events: mpsc::UnboundedReceiver<WorkerEvent>,
        /// The worker's own directory: the unpacked Python package, and
        /// `tmp`, its `TMPDIR`. The agent removes it when it retires the
        /// worker.
        work_dir: PathBuf,
        tmp_dir: PathBuf,
        /// The jobs it may take next. `None`: it ends with its job.
        key: Option<WarmKey>,
        /// The count of the jobs that the worker got.
        jobs: u32,
        /// It loaded its package with a load-only job, and has run no job
        /// since (CLOACINA-T-1159).
        loaded: bool,
        /// Past its job cap: the worker that replaces it, as it loads.
        replacement: Option<Arc<std::sync::atomic::AtomicU8>>,
        idle_since: Instant,
        /// While idle: the watch that counts its memory for the agent, and
        /// where the watchdog says it killed it.
        idle_watch: Option<crate::memory::WatchGuard>,
        idle_stop: Option<mpsc::UnboundedReceiver<StopReason>>,
        /// CLOACINA-T-1091: where the reader of the worker's stdout and
        /// stderr puts the lines of the job that runs now.
        output: crate::output::CaptureSlot,
    }

    /// How one job on a worker ended.
    enum JobEnd {
        /// The worker gave a result. `reusable`: it may take another job;
        /// `stopped`: the agent killed it (the result came first).
        Done {
            outcome: AgentOutcome,
            reusable: bool,
            stopped: bool,
        },
        /// The worker exited with no result, or the agent stopped it.
        Ended(PacketEnd),
        /// A warm worker that could not take the job: it died while idle.
        NotTaken,
    }

    async fn supervise(
        input: &mut WorkerInput,
        info: &JobInfo,
        settings: &WorkerSettings,
        cancel: &mut Option<oneshot::Receiver<()>>,
    ) -> PacketEnd {
        let memory_limit = settings.memory_limit_for(info.memory_request);
        let pool = &settings.warm;
        let key = pool.config.enabled().then(|| input.warm_key(memory_limit));
        // A warm worker of the key, else a new one.
        let mut warm = match &key {
            Some(key) => pool.take(key, memory_limit).await,
            None => None,
        };
        loop {
            let (mut worker, is_warm) = match warm.take() {
                Some(worker) => (worker, true),
                None => match start_worker(info, settings, memory_limit, key.clone()).await {
                    Ok(worker) => (worker, false),
                    Err(end) => return end,
                },
            };
            let end = run_on(&mut worker, input, info, settings, memory_limit, cancel).await;
            if !matches!(end, JobEnd::NotTaken) {
                pool.count(|c| {
                    if is_warm {
                        c.warm_starts += 1;
                    } else {
                        c.cold_starts += 1;
                    }
                });
            }
            match end {
                // It died while idle: a new worker takes the job.
                JobEnd::NotTaken => {
                    pool.count_retired("dead");
                    retire(worker).await;
                }
                JobEnd::Done {
                    outcome,
                    reusable,
                    stopped,
                } => {
                    if worker.key.is_none() || stopped {
                        retire(worker).await;
                    } else if !reusable {
                        // Info: a task stuck past its time limit in code
                        // that does not await ends here (CLOACINA-T-1310).
                        info!(
                            pid = worker.pid,
                            job = %info.name,
                            "the job changed the environment, left a process running, or \
                             did not stop at its time limit; the worker is not used again"
                        );
                        pool.count_retired("dirty");
                        retire(worker).await;
                    } else {
                        pool.give_back(worker, memory_limit, settings, input, info)
                            .await;
                    }
                    return PacketEnd::Report(outcome);
                }
                JobEnd::Ended(end) => {
                    retire(worker).await;
                    return end;
                }
            }
        }
    }

    /// How long a reactor's worker may take to load its packages.
    const REACTOR_LOAD_ALLOWANCE: Duration = Duration::from_secs(300);

    /// Starts a worker for a reactor and keeps it until it ends
    /// (CLOACINA-T-1318). It has no time limit and no CPU limit. The memory
    /// watchdog holds it to its request, else to the default share. The
    /// worker is never a warm worker.
    ///
    /// `on_event` gets what the worker says. The agent writes each line of
    /// `control` to the worker. Returns after the worker process exits and
    /// the agent kills its process group.
    pub(crate) async fn run_reactor_worker(
        job: crate::reactor::ReactorJob,
        settings: &WorkerSettings,
        cancel: &mut oneshot::Receiver<()>,
        control: &mut mpsc::UnboundedReceiver<String>,
        replay: Vec<String>,
        on_event: &mut (dyn FnMut(crate::reactor::RunnerEvent) + Send),
    ) -> crate::reactor::RunnerEnd {
        use crate::reactor::{RunnerEnd, RunnerEvent};
        let mut input = WorkerInput::Reactor(job);
        let info = input.info();
        let memory_limit = settings.memory_limit_for(info.memory_request);
        let mut worker = match start_worker(&info, settings, memory_limit, None).await {
            Ok(worker) => worker,
            Err(end) => return RunnerEnd::Exited(format!("{end:?}")),
        };
        let pid = worker.pid;
        input.set_run(
            worker.work_dir.clone(),
            settings.log_format.to_string(),
            settings.max_unpacked_bytes,
        );
        let mut line = match serde_json::to_vec(&input) {
            Ok(line) => line,
            Err(e) => {
                retire(worker).await;
                return RunnerEnd::Exited(format!("serialize the reactor job: {e}"));
            }
        };
        line.push(b'\n');
        let (stop_tx, mut stop_rx) = mpsc::unbounded_channel::<StopReason>();
        let _watch = settings.watchdog.watch(pid, memory_limit, stop_tx);
        let taken = match worker.stdin.as_mut() {
            Some(pipe) => pipe.write_all(&line).await.is_ok() && pipe.flush().await.is_ok(),
            None => false,
        };
        drop(line);
        if !taken {
            retire(worker).await;
            return RunnerEnd::Exited("the worker did not take the reactor job".to_string());
        }
        // CLOACINA-T-1320: the events the worker before this one had and
        // that no stored checkpoint covers, in their order, before any new
        // one.
        for line in replay {
            write_control_line(&mut worker, line).await;
        }

        let load_deadline = tokio::time::sleep(REACTOR_LOAD_ALLOWANCE);
        tokio::pin!(load_deadline);
        let mut started = false;
        let mut events_open = true;
        let mut control_open = true;
        let end = loop {
            tokio::select! {
                status = worker.child.wait() => {
                    // What the worker left in its process group can hold the
                    // result pipe open.
                    kill_child_group(pid);
                    let reason = late_event(&mut worker.events, |event| {
                        runner_event(event).map(&mut *on_event).err()
                    })
                    .await;
                    break RunnerEnd::Exited(reason.unwrap_or_else(|| exit_message(status)));
                }
                event = worker.events.recv(), if events_open => match event.map(runner_event) {
                    Some(Ok(event)) => {
                        started |= matches!(event, RunnerEvent::Started);
                        on_event(event);
                    }
                    Some(Err(message)) => break RunnerEnd::Exited(message),
                    None => events_open = false,
                },
                line = control.recv(), if control_open => match line {
                    Some(line) => write_control_line(&mut worker, line).await,
                    None => control_open = false,
                },
                Some(reason) = stop_rx.recv() => {
                    log_reactor_stop(pid, &info, &reason);
                    break RunnerEnd::Exited(stop_message(reason));
                }
                () = &mut load_deadline, if !started => {
                    break RunnerEnd::Exited(format!(
                        "the reactor did not load within {} s",
                        REACTOR_LOAD_ALLOWANCE.as_secs()
                    ));
                }
                _ = &mut *cancel => break RunnerEnd::Stopped,
            }
        };
        retire(worker).await;
        end
    }

    /// What a reactor's worker said, as an event for the runner. A reactor's
    /// worker gives a result only when it cannot load or run the reactor:
    /// then the message of the result.
    fn runner_event(event: WorkerEvent) -> Result<crate::reactor::RunnerEvent, String> {
        use crate::reactor::RunnerEvent;
        match event {
            WorkerEvent::Started => Ok(RunnerEvent::Started),
            WorkerEvent::Status { report } => Ok(RunnerEvent::Status(report)),
            WorkerEvent::Metrics { delta } => Ok(RunnerEvent::Metrics(delta)),
            WorkerEvent::Checkpoint {
                version,
                state,
                firings,
                covered,
                mark,
            } => Ok(RunnerEvent::Checkpoint {
                version,
                state,
                firings,
                covered,
                mark,
            }),
            WorkerEvent::Done { outcome, .. } => Err(crate::reactor::failure_message(outcome)),
        }
    }

    /// Logs that the agent stops the worker of a reactor, for `reason`.
    fn log_reactor_stop(pid: u32, info: &JobInfo, reason: &StopReason) {
        info!(pid, reactor = %info.name, ?reason, "the agent stops the reactor's worker");
    }

    /// Writes one control line to the stdin of a reactor's worker. When the
    /// worker does not take it, the exit of the worker shows it.
    async fn write_control_line(worker: &mut Worker, mut line: String) {
        line.push('\n');
        if let Some(pipe) = worker.stdin.as_mut() {
            let _ = pipe.write_all(line.as_bytes()).await;
            let _ = pipe.flush().await;
        }
    }

    /// Why a reactor's worker process exited.
    fn exit_message(status: std::io::Result<std::process::ExitStatus>) -> String {
        match status {
            Ok(status) => match status.signal() {
                Some(signal) => format!("the worker was killed by signal {signal}"),
                None => format!("the worker exited with {status}"),
            },
            Err(e) => format!("wait for the worker: {e}"),
        }
    }

    /// Why the agent stopped a reactor's worker.
    fn stop_message(reason: StopReason) -> String {
        match reason {
            StopReason::OverLimit { used, limit } => format!(
                "the reactor's worker used {} of memory, over its limit of {}",
                format_bytes(used),
                format_bytes(limit)
            ),
            other => format!("the agent stopped the reactor's worker: {other:?}"),
        }
    }

    /// End a worker: kill its process group, wait for it, take what it left
    /// out of the process table, and remove its directory.
    async fn retire(mut worker: Worker) {
        worker.idle_watch = None;
        kill_child_group(worker.pid);
        worker.stdin = None;
        let _ = worker.child.wait().await;
        reap_group(worker.pid).await;
        let _ = tokio::fs::remove_dir_all(&worker.work_dir).await;
    }

    /// Whether the worker holds more than `percent` of `limit`.
    async fn over_memory(pid: u32, limit: Option<u64>, percent: u64) -> bool {
        let Some(limit) = limit else {
            return false;
        };
        let used = tokio::task::spawn_blocking(move || {
            crate::memory::worker_memory(&[pid]).get(&pid).copied()
        })
        .await
        .ok()
        .flatten();
        used.is_some_and(|used| used.saturating_mul(100) > limit.saturating_mul(percent))
    }

    /// The states of the replacement of a worker at its job cap.
    const REPLACEMENT_LOADING: u8 = 0;
    const REPLACEMENT_READY: u8 = 1;
    const REPLACEMENT_FAILED: u8 = 2;

    /// Whether `tmp` is a directory of its own (not a link) that its owner
    /// can use, with nothing in it. The check is one `lstat` and one read of
    /// the directory, on this thread (CLOACINA-T-1159).
    pub(crate) fn tmp_is_clean(tmp: &std::path::Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(tmp)
            .is_ok_and(|m| m.file_type().is_dir() && m.permissions().mode() & 0o700 == 0o700)
            && std::fs::read_dir(tmp).is_ok_and(|mut entries| entries.next().is_none())
    }

    /// Leaves a worker's `TMPDIR` an empty directory, for the next job
    /// (CLOACINA-T-1126). A job that wrote nothing there costs one check, and
    /// the directory stays as it is. In all other cases the agent removes
    /// what is there and makes the directory again. Such a case is a file in
    /// it, a link or a file in its place, or a directory the agent cannot
    /// read. The path stays: Python keeps the one it found. `false`: the
    /// agent could not make it empty, and the worker must go.
    pub(crate) async fn reset_tmp(tmp: &std::path::Path) -> bool {
        if tmp_is_clean(tmp) {
            return true;
        }
        let tmp = tmp.to_path_buf();
        tokio::task::spawn_blocking(move || {
            match std::fs::symlink_metadata(&tmp) {
                Ok(meta) if meta.file_type().is_dir() => {
                    let _ = std::fs::remove_dir_all(&tmp);
                }
                Ok(_) => {
                    let _ = std::fs::remove_file(&tmp);
                }
                Err(_) => {}
            }
            let _ = std::fs::create_dir_all(&tmp);
            tmp_is_clean(&tmp)
        })
        .await
        .unwrap_or(false)
    }

    impl Worker {
        #[cfg(test)]
        pub(crate) fn pid(&self) -> u32 {
            self.pid
        }

        /// Why an idle worker must not take another job, from what the agent
        /// knows without a read of its memory.
        fn unfit(&mut self, idle_timeout: Duration) -> Option<&'static str> {
            // The watchdog killed it for the agent's memory: it may not have
            // exited yet.
            if self
                .idle_stop
                .as_mut()
                .is_some_and(|stop| stop.try_recv().is_ok())
            {
                return Some("pressure");
            }
            if !matches!(self.child.try_wait(), Ok(None)) {
                return Some("dead");
            }
            if self.idle_since.elapsed() > idle_timeout {
                return Some("idle");
            }
            None
        }
    }

    impl WarmPool {
        /// Make each idle worker look idle for `by` longer than it has been,
        /// so a test need not wait out an idle time (CLOACINA-T-1291).
        #[cfg(test)]
        pub(crate) fn age_idle(&self, by: Duration) {
            for worker in self
                .idle
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter_mut()
            {
                worker.idle_since = worker
                    .idle_since
                    .checked_sub(by)
                    .expect("the clock is older than the age");
            }
        }

        /// An idle warm worker of `key`, the one used last. On the way, the
        /// agent retires the workers of the key that are unfit.
        async fn take(
            self: &Arc<Self>,
            key: &WarmKey,
            memory_limit: Option<u64>,
        ) -> Option<Worker> {
            loop {
                let found = {
                    let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
                    idle.iter()
                        .rposition(|w| w.key.as_ref() == Some(key))
                        .map(|at| idle.remove(at))
                };
                let mut worker = found?;
                let reason = match worker.unfit(self.config.idle_timeout) {
                    Some(reason) => Some(reason),
                    None if over_memory(
                        worker.pid,
                        memory_limit,
                        self.config.max_memory_percent,
                    )
                    .await =>
                    {
                        Some("memory")
                    }
                    None => None,
                };
                match reason {
                    None => return Some(worker),
                    Some(reason) => {
                        self.count_retired(reason);
                        retire(worker).await;
                    }
                }
            }
        }

        /// A worker whose job ended well and left it clean: keep it for the
        /// next job of its key, or retire it.
        ///
        /// At its job cap (CLOACINA-T-1159), the agent does not retire a
        /// worker at once. A new worker of its key loads the package in the
        /// background. The old one takes the jobs of its key until the new
        /// one is idle. So no job of the key waits for a cold start. If the
        /// new worker cannot load, the agent retires the old one on its next
        /// return.
        async fn give_back(
            self: &Arc<Self>,
            mut worker: Worker,
            memory_limit: Option<u64>,
            settings: &WorkerSettings,
            input: &WorkerInput,
            info: &JobInfo,
        ) {
            if over_memory(worker.pid, memory_limit, self.config.max_memory_percent).await {
                self.count_retired("memory");
                retire(worker).await;
                return;
            }
            if worker.jobs >= self.config.max_jobs {
                let state = worker
                    .replacement
                    .as_ref()
                    .map(|s| s.load(std::sync::atomic::Ordering::SeqCst));
                match state {
                    None => match input.warm_up() {
                        Some(job) => {
                            worker.replacement = Some(self.start_replacement(
                                settings,
                                input,
                                job,
                                info,
                                memory_limit,
                                worker.pid,
                            ));
                        }
                        // A poll: retired at the cap, as before.
                        None => {
                            self.count_retired("max_jobs");
                            retire(worker).await;
                            return;
                        }
                    },
                    Some(REPLACEMENT_LOADING) => {}
                    // Replaced, or the replacement failed: the old worker
                    // goes. Its job is done and it runs nothing: the report
                    // does not wait for its end.
                    Some(_) => {
                        self.count_retired("max_jobs");
                        tokio::spawn(retire(worker));
                        return;
                    }
                }
            }
            // Nothing a job wrote to its temporary directory is there for
            // the next one.
            if !reset_tmp(&worker.tmp_dir).await {
                self.count_retired("dirty");
                retire(worker).await;
                return;
            }
            self.park(worker, &settings.watchdog, None).await;
        }

        /// Puts a worker on the idle list, where the watchdog counts it for
        /// the agent's memory. `replaces`: the pid of an idle worker whose
        /// place it takes, and the state to set to [`REPLACEMENT_READY`] in
        /// the same lock.
        async fn park(
            self: &Arc<Self>,
            mut worker: Worker,
            watchdog: &Arc<Watchdog>,
            replaces: Option<(u32, &std::sync::atomic::AtomicU8)>,
        ) {
            let (stop_tx, stop_rx) = mpsc::unbounded_channel();
            worker.idle_watch = Some(watchdog.watch_idle(worker.pid, stop_tx));
            worker.idle_stop = Some(stop_rx);
            worker.idle_since = Instant::now();
            let (replaced, evicted) = {
                let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
                let replaced = replaces.and_then(|(pid, state)| {
                    state.store(REPLACEMENT_READY, std::sync::atomic::Ordering::SeqCst);
                    idle.iter()
                        .position(|w| w.pid == pid)
                        .map(|at| idle.remove(at))
                });
                idle.push(worker);
                let evicted = (idle.len() > self.config.max_idle).then(|| idle.remove(0));
                (replaced, evicted)
            };
            if let Some(old) = replaced {
                self.count_retired("max_jobs");
                retire(old).await;
            }
            if let Some(oldest) = evicted {
                self.count_retired("pool_full");
                retire(oldest).await;
            }
            self.start_sweeper();
        }

        /// Starts the worker that replaces the worker `old_pid` at its job
        /// cap (CLOACINA-T-1159). A new process of the same key loads the
        /// package with a load-only job ([`WorkerInput::warm_up`]: no
        /// secrets, no job data). Then it takes the old one's place on the
        /// idle list. It holds no slot. While it loads, the watchdog holds it
        /// to the key's memory limit, and the load allowance bounds its time.
        fn start_replacement(
            self: &Arc<Self>,
            settings: &WorkerSettings,
            input: &WorkerInput,
            mut job: WorkerInput,
            info: &JobInfo,
            memory_limit: Option<u64>,
            old_pid: u32,
        ) -> Arc<std::sync::atomic::AtomicU8> {
            let state = Arc::new(std::sync::atomic::AtomicU8::new(REPLACEMENT_LOADING));
            let pool = self.clone();
            let settings = settings.clone();
            let info = JobInfo {
                stop_id: None,
                timeout_seconds: info.timeout_seconds,
                memory_request: info.memory_request,
                name: info.name.clone(),
                noun: info.noun,
                long_lived: false,
            };
            let key = input.warm_key(memory_limit);
            let shared = state.clone();
            tokio::spawn(async move {
                let loaded = pool
                    .load_replacement(
                        &settings,
                        &mut job,
                        &info,
                        memory_limit,
                        key,
                        old_pid,
                        &shared,
                    )
                    .await;
                if !loaded {
                    shared.store(REPLACEMENT_FAILED, std::sync::atomic::Ordering::SeqCst);
                }
            });
            state
        }

        #[allow(clippy::too_many_arguments)]
        async fn load_replacement(
            self: &Arc<Self>,
            settings: &WorkerSettings,
            job: &mut WorkerInput,
            info: &JobInfo,
            memory_limit: Option<u64>,
            key: WarmKey,
            old_pid: u32,
            state: &std::sync::atomic::AtomicU8,
        ) -> bool {
            let mut worker = match start_worker(info, settings, memory_limit, Some(key)).await {
                Ok(worker) => worker,
                Err(_) => return false,
            };
            let mut no_cancel = None;
            let end = run_on(
                &mut worker,
                job,
                info,
                settings,
                memory_limit,
                &mut no_cancel,
            )
            .await;
            let loaded = matches!(
                end,
                JobEnd::Done {
                    outcome: AgentOutcome::Success { .. },
                    reusable: true,
                    stopped: false,
                }
            );
            if !loaded || !reset_tmp(&worker.tmp_dir).await {
                debug!(
                    pid = worker.pid,
                    job = %info.name,
                    "the replacement of a warm worker did not load its package"
                );
                retire(worker).await;
                return false;
            }
            worker.jobs = 0;
            worker.loaded = true;
            self.park(worker, &settings.watchdog, Some((old_pid, state)))
                .await;
            true
        }

        /// Retire idle workers past their idle time, and dead ones, on a
        /// timer. One per pool, started with its first idle worker.
        fn start_sweeper(self: &Arc<Self>) {
            if self.sweeper.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let pool = Arc::downgrade(self);
            let every = (self.config.idle_timeout / 4)
                .clamp(Duration::from_millis(50), Duration::from_secs(5));
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(every);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    ticker.tick().await;
                    let Some(pool) = pool.upgrade() else {
                        break;
                    };
                    pool.sweep().await;
                }
            });
        }

        async fn sweep(&self) {
            let gone: Vec<(Worker, &'static str)> = {
                let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
                let mut gone = Vec::new();
                let mut at = 0;
                while at < idle.len() {
                    match idle[at].unfit(self.config.idle_timeout) {
                        Some(reason) => gone.push((idle.remove(at), reason)),
                        None => at += 1,
                    }
                }
                gone
            };
            for (worker, reason) in gone {
                debug!(pid = worker.pid, reason, "retiring a warm worker");
                self.count_retired(reason);
                retire(worker).await;
            }
        }
    }

    /// Start a worker process. `key`: it may take more jobs of this key.
    async fn start_worker(
        info: &JobInfo,
        settings: &WorkerSettings,
        memory_limit: Option<u64>,
        key: Option<WarmKey>,
    ) -> Result<Worker, PacketEnd> {
        let noun = info.noun;
        // A directory of its own: the Python package is unpacked there, and
        // the worker's TMPDIR is in it. Removed when the worker is retired.
        let work_dir = settings.work_root.join(uuid_like());
        let tmp_dir = work_dir.join("tmp");
        if let Err(e) = tokio::fs::create_dir_all(&tmp_dir).await {
            return Err(failure(
                FailureClassification::Transient,
                format!("create the worker directory {work_dir:?}: {e}"),
            ));
        }

        let (result_read, result_write) = match std::io::pipe() {
            Ok(pipe) => pipe,
            Err(e) => {
                return Err(failure(
                    FailureClassification::Transient,
                    format!("open the result pipe of the worker: {e}"),
                ));
            }
        };
        let result_fd = result_write.as_raw_fd();
        // CLOACINA-T-1091: stdout and stderr are one pipe, read as one
        // stream.
        let (output_read, output_write) = match std::io::pipe() {
            Ok(pipe) => pipe,
            Err(e) => {
                return Err(failure(
                    FailureClassification::Transient,
                    format!("open the output pipe of the worker: {e}"),
                ));
            }
        };
        let output_write_err = match output_write.try_clone() {
            Ok(pipe) => pipe,
            Err(e) => {
                return Err(failure(
                    FailureClassification::Transient,
                    format!("open the output pipe of the worker: {e}"),
                ));
            }
        };
        let mut rlimits = worker_rlimits(
            memory_limit,
            info.timeout_seconds,
            settings.address_space_factor,
        );
        // CPU seconds count for the life of the process. A worker that may
        // take more jobs gets no ceiling here; it sets its own soft limit
        // before each job (`limit_cpu_for_job`).
        if key.is_some() || info.long_lived {
            rlimits.cpu_s = u64::MAX;
        }
        let mut policy = ChildPolicy::worker(rlimits)
            .capped_at_own_limits()
            .env(RESULT_FD_ENV, result_fd.to_string())
            .env("TMPDIR", &tmp_dir)
            // CLOACINA-T-1091: a Python task's lines reach the pipe as it
            // writes them, so none is still in a buffer at the end line.
            .env("PYTHONUNBUFFERED", "1");
        for (name, value) in &settings.env {
            policy = policy.env(name, value);
        }
        let Some(program) = settings.program.to_str() else {
            return Err(failure(
                FailureClassification::Transient,
                "the path of the agent binary is not UTF-8".to_string(),
            ));
        };
        let mut cmd = build_child_command(program, &policy, ChildStep::Build);
        cmd.args(&settings.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(output_write))
            .stderr(Stdio::from(output_write_err));
        // SAFETY: the closure runs after fork and before exec. It calls only
        // the `close_range` system call and `fcntl`, which are
        // async-signal-safe, and does not allocate. It lets the write end of
        // the result pipe pass the exec, in this child only.
        unsafe {
            cmd.pre_exec(move || {
                // CLOACINA-T-1252: no descriptor of the agent above stdio
                // reaches the worker, also one that native code in an inline
                // task opened without close-on-exec. Stdio is already in
                // place. A kernel older than 5.11 refuses the flag; the
                // descriptors the agent opens itself are close-on-exec anyway.
                #[cfg(target_os = "linux")]
                {
                    let first_above_stdio: libc::c_uint = 3;
                    libc::syscall(
                        libc::SYS_close_range,
                        first_above_stdio,
                        libc::c_uint::MAX,
                        libc::CLOSE_RANGE_CLOEXEC,
                    );
                }
                let flags = libc::fcntl(result_fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(result_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut cmd = tokio::process::Command::from(cmd);
        cmd.kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                return Err(failure(
                    FailureClassification::Transient,
                    format!("start the {noun}'s worker process: {e}"),
                ));
            }
        };
        drop(result_write);
        // The agent's copies of the write ends of the output pipe go with
        // the command, so the pipe closes when the worker's group has exited.
        drop(cmd);
        let pid = child.id().unwrap_or(0);
        let output = crate::output::spawn_reader(output_read, pid);
        // The jobs go in on stdin. The pipe stays open for the life of the
        // worker: the worker reads its end to learn that the agent is gone.
        let stdin = child.stdin.take();

        // The worker's events, read on a blocking thread for its life.
        let (event_tx, events) = mpsc::unbounded_channel::<WorkerEvent>();
        tokio::task::spawn_blocking(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(result_read).lines() {
                let Ok(line) = line else { break };
                if let Ok(event) = serde_json::from_str::<WorkerEvent>(&line)
                    && event_tx.send(event).is_err()
                {
                    break;
                }
            }
        });
        Ok(Worker {
            child,
            pid,
            stdin,
            events,
            work_dir,
            tmp_dir,
            key,
            jobs: 0,
            loaded: false,
            replacement: None,
            idle_since: Instant::now(),
            idle_watch: None,
            idle_stop: None,
            output,
        })
    }

    /// How long the agent waits, after a job ended, for the rest of its
    /// output to come through the pipe (CLOACINA-T-1091).
    const OUTPUT_DRAIN: Duration = Duration::from_secs(2);

    /// Run one job on a worker, and keep the end of a task's output for its
    /// report (CLOACINA-T-1091).
    async fn run_on(
        worker: &mut Worker,
        input: &mut WorkerInput,
        info: &JobInfo,
        settings: &WorkerSettings,
        memory_limit: Option<u64>,
        cancel: &mut Option<oneshot::Receiver<()>>,
    ) -> JobEnd {
        let captured = begin_capture(worker, input, settings);
        let end = run_job_on(worker, input, info, settings, memory_limit, cancel).await;
        if let Some((key, mut done)) = captured {
            if matches!(end, JobEnd::NotTaken) {
                // The job goes to another worker, with a capture of its own.
                worker
                    .output
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
            } else {
                let output = match tokio::time::timeout(OUTPUT_DRAIN, &mut done).await {
                    Ok(Ok(output)) => Some(output),
                    // The end line did not come in time (a process the task
                    // started still holds the pipe): close the capture here.
                    _ => {
                        crate::output::close(&worker.output);
                        done.try_recv().ok()
                    }
                };
                if let Some(output) = output {
                    crate::output::keep_output(key, output);
                }
            }
        }
        end
    }

    /// Open the capture of a task's output on the worker, before the job goes
    /// in. Returns the key of the attempt and where its output comes. `None`
    /// for a poll, a reactor and a load-only job.
    fn begin_capture(
        worker: &mut Worker,
        input: &mut WorkerInput,
        settings: &WorkerSettings,
    ) -> Option<(
        String,
        oneshot::Receiver<cloacina_fleet_protocol::AttemptOutput>,
    )> {
        let WorkerInput::Task(job) = input else {
            return None;
        };
        // CLOACINA-T-1159: a load-only job has no attempt; its lines go to
        // the agent's log with no task ids, as a worker's start does.
        if job.warm_up {
            return None;
        }
        let packet = &job.packet;
        let max_bytes = packet
            .output_max_bytes
            .unwrap_or(cloacina_fleet_protocol::DEFAULT_TASK_OUTPUT_MAX_BYTES);
        let end_line = crate::output::new_end_line();
        job.output_end = Some(end_line.clone());
        let masker = if settings.mask_task_output {
            crate::output::Masker::new(
                job.secrets
                    .values()
                    .flat_map(|fields| fields.values().cloned()),
            )
        } else {
            crate::output::Masker::off()
        };
        let span = cloacina::task_logs::task_span(
            packet.tenant_id.as_deref().unwrap_or("public"),
            &packet.task_name,
            &packet.workflow_execution_id,
            packet.attempt,
            packet.dispatch_id.as_deref(),
        );
        let (tx, rx) = oneshot::channel();
        let capture = crate::output::Capture::new(span, masker, max_bytes, end_line, tx);
        *worker.output.lock().unwrap_or_else(|e| e.into_inner()) = Some(capture);
        Some((
            crate::output::output_key(
                &packet.task_execution_id,
                packet.attempt,
                packet.dispatch_id.as_deref(),
            ),
            rx,
        ))
    }

    /// Run one job on a worker and hold it to the job's limits. Returns when
    /// the worker gave its result, or when it has exited.
    async fn run_job_on(
        worker: &mut Worker,
        input: &mut WorkerInput,
        info: &JobInfo,
        settings: &WorkerSettings,
        memory_limit: Option<u64>,
        cancel: &mut Option<oneshot::Receiver<()>>,
    ) -> JobEnd {
        let noun = info.noun;
        let pid = worker.pid;
        let time_limit = Duration::from_secs(u64::from(info.timeout_seconds.max(1)));
        input.set_run(
            worker.work_dir.clone(),
            settings.log_format.to_string(),
            settings.max_unpacked_bytes,
        );
        let line = match serde_json::to_vec(&*input) {
            Ok(mut line) => {
                line.push(b'\n');
                line
            }
            Err(e) => {
                return JobEnd::Ended(failure(
                    FailureClassification::Validation,
                    format!("serialize the worker job: {e}"),
                ));
            }
        };

        // The idle watch ends; the job's watch, with its limit, starts.
        worker.idle_watch = None;
        worker.idle_stop = None;
        let (stop_tx, mut stop_rx) = mpsc::unbounded_channel::<StopReason>();
        let _watch = settings.watchdog.watch(pid, memory_limit, stop_tx);

        let taken = write_job_line(worker, line).await;
        if !taken && (worker.jobs > 0 || worker.loaded) {
            return JobEnd::NotTaken;
        }
        worker.jobs += 1;
        worker.loaded = false;

        let oom_kills_before = oom_kill_count();
        let job_start = Instant::now();
        let hard_deadline = job_start + time_limit + LOAD_ALLOWANCE;
        let mut deadline = hard_deadline;
        let mut started = false;
        let mut stop: Option<StopReason> = None;
        let mut events_open = true;
        let status = loop {
            tokio::select! {
                status = worker.child.wait() => break status,
                event = worker.events.recv(), if events_open => match event {
                    Some(WorkerEvent::Started) => {
                        started = true;
                        // A task's worker holds the task to its limit itself
                        // (CLOACINA-T-1310): its report gets a moment first.
                        let grace = if noun == "task" { KILL_GRACE } else { Duration::ZERO };
                        deadline = (Instant::now() + time_limit + grace).min(hard_deadline);
                    }
                    // The result stands, even when the agent was stopping
                    // the worker at the same time.
                    Some(WorkerEvent::Done { outcome, reusable }) => {
                        return JobEnd::Done {
                            outcome,
                            reusable,
                            stopped: stop.is_some(),
                        };
                    }
                    // Only a reactor's worker writes these.
                    Some(
                        WorkerEvent::Checkpoint { .. }
                        | WorkerEvent::Status { .. }
                        | WorkerEvent::Metrics { .. },
                    ) => {}
                    None => events_open = false,
                },
                Some(reason) = stop_rx.recv(), if stop.is_none() => {
                    log_stop(pid, info, &reason);
                    stop = Some(reason);
                    kill_child_group(pid);
                }
                _ = tokio::time::sleep_until(deadline.into()), if stop.is_none() => {
                    log_past_limit(pid, info);
                    stop = Some(StopReason::TimeLimit);
                    kill_child_group(pid);
                }
                cancelled = async { cancel.as_mut().expect("guarded").await },
                    if cancel.is_some() && stop.is_none() =>
                {
                    *cancel = None;
                    if cancelled.is_ok() {
                        log_cancelled(pid, info);
                        stop = Some(StopReason::Cancelled);
                        kill_child_group(pid);
                    }
                }
            }
        };
        // The worker has exited. Kill what it left in its process group, and
        // let the agent's end of stdin go.
        kill_child_group(pid);
        worker.stdin = None;
        reap_group(pid).await;

        // A result written just before the exit may still be on its way.
        if stop.is_none()
            && events_open
            && let Some(outcome) = late_event(&mut worker.events, |event| match event {
                WorkerEvent::Done { outcome, .. } => Some(outcome),
                _ => None,
            })
            .await
        {
            return JobEnd::Done {
                outcome,
                reusable: false,
                stopped: true,
            };
        }
        match stop {
            Some(reason) => JobEnd::Ended(stopped_end(reason, started, info, time_limit)),
            None => ended_with_no_result(status, oom_kills_before, pid, info),
        }
    }

    /// Writes the job line to the stdin of the worker, then zeroes the line:
    /// it holds the secrets. Gives true when the worker took it.
    async fn write_job_line(worker: &mut Worker, mut line: Vec<u8>) -> bool {
        let pid = worker.pid;
        let taken = match worker.stdin.as_mut() {
            Some(pipe) => match pipe.write_all(&line).await {
                Ok(()) => pipe.flush().await.is_ok(),
                Err(e) => {
                    debug!(pid, error = %e, "the worker did not take its job");
                    false
                }
            },
            None => false,
        };
        // The line holds the secrets: do not keep it.
        line.iter_mut().for_each(|b| *b = 0);
        drop(line);
        taken
    }

    /// Logs that the agent stops the worker of a job, for `reason`.
    fn log_stop(pid: u32, info: &JobInfo, reason: &StopReason) {
        info!(
            pid,
            job = %info.name,
            kind = info.noun,
            reason = ?reason,
            "stopping the worker"
        );
    }

    /// Logs that a job is past its time limit, and that the agent stops its
    /// worker.
    fn log_past_limit(pid: u32, info: &JobInfo) {
        info!(
            pid,
            job = %info.name,
            kind = info.noun,
            limit_s = info.timeout_seconds,
            "past its time limit; stopping the worker"
        );
    }

    /// Logs that the server cancelled the dispatch of a job, and that the
    /// agent stops its worker.
    fn log_cancelled(pid: u32, info: &JobInfo) {
        info!(
            pid,
            job = %info.name,
            kind = info.noun,
            dispatch_id = ?info.stop_id,
            "the server cancelled the dispatch; stopping its worker"
        );
    }

    /// The end of a job that the agent stopped, for `reason`. `started`
    /// tells whether the worker wrote `Started`: before it, the worker was
    /// loading the package (CLOACINA-T-1505).
    fn stopped_end(
        reason: StopReason,
        started: bool,
        info: &JobInfo,
        time_limit: Duration,
    ) -> PacketEnd {
        let noun = info.noun;
        match reason {
            StopReason::Cancelled => PacketEnd::Cancelled,
            // CLOACINA-T-1505: no `Started` yet, so the worker was loading
            // the package.
            StopReason::OverLimit { used, limit } => failure(
                FailureClassification::TaskError,
                format!(
                    "{noun} exceeded its memory limit of {}{}: it used {}, and the agent stopped it",
                    format_bytes(limit),
                    if started {
                        ""
                    } else {
                        " while loading the package"
                    },
                    format_bytes(used)
                ),
            ),
            StopReason::AgentOutOfMemory {
                used,
                agent_used,
                agent_total,
            } => failure(
                FailureClassification::Transient,
                format!(
                    "the agent ran out of memory ({} of {} in use): it stopped this {noun}, its \
                 largest, which used {}",
                    format_bytes(agent_used),
                    format_bytes(agent_total),
                    format_bytes(used)
                ),
            ),
            StopReason::TimeLimit if started => failure(
                FailureClassification::Timeout,
                format!("{noun} exceeded timeout of {}s", info.timeout_seconds),
            ),
            StopReason::TimeLimit => failure(
                FailureClassification::Timeout,
                format!(
                    "{noun} did not start within {}s (its time limit of {}s and {}s to load the \
                 package)",
                    (time_limit + LOAD_ALLOWANCE).as_secs(),
                    info.timeout_seconds,
                    LOAD_ALLOWANCE.as_secs()
                ),
            ),
        }
    }

    /// The end of a job whose worker exited with no result and that the
    /// agent did not stop. A kill by the kernel after a new OOM kill is the
    /// agent out of memory; else the message gives the signal or the status.
    fn ended_with_no_result(
        status: std::io::Result<std::process::ExitStatus>,
        oom_kills_before: Option<u64>,
        pid: u32,
        info: &JobInfo,
    ) -> JobEnd {
        let noun = info.noun;
        let status = match status {
            Ok(status) => status,
            Err(e) => {
                return JobEnd::Ended(failure(
                    FailureClassification::Transient,
                    format!("wait for the {noun}'s worker process: {e}"),
                ));
            }
        };
        let oom_killed = matches!(
            (oom_kills_before, oom_kill_count()),
            (Some(before), Some(after)) if after > before
        );
        warn!(
            pid,
            job = %info.name,
            kind = noun,
            status = %status,
            oom_killed,
            "the worker ended with no result"
        );
        if status.signal() == Some(libc::SIGKILL) && oom_killed {
            return JobEnd::Ended(failure(
                FailureClassification::Transient,
                format!("the agent ran out of memory: the kernel killed the {noun}'s worker"),
            ));
        }
        let why = match status.signal() {
            Some(libc::SIGKILL) => "it was killed (signal 9), not by the agent".to_string(),
            Some(libc::SIGXCPU) => {
                "it used more CPU time than its limit allows (signal SIGXCPU)".to_string()
            }
            Some(signal) => format!("signal {signal}"),
            None => format!("{status}"),
        };
        JobEnd::Ended(failure(
            FailureClassification::TaskError,
            format!("the {noun}'s worker process ended with no result: {why}"),
        ))
    }

    /// Reads what the worker wrote just before it exited, for up to 2
    /// seconds. Gives the first thing that `take` gives for an event.
    async fn late_event<T>(
        events: &mut mpsc::UnboundedReceiver<WorkerEvent>,
        mut take: impl FnMut(WorkerEvent) -> Option<T>,
    ) -> Option<T> {
        let drain = async {
            while let Some(event) = events.recv().await {
                let taken = take(event);
                if taken.is_some() {
                    return taken;
                }
            }
            None
        };
        tokio::time::timeout(Duration::from_secs(2), drain)
            .await
            .ok()
            .flatten()
    }

    /// Takes the dead processes that a task left behind out of the process
    /// table.
    ///
    /// The task can start a process and not wait for it. When the agent is
    /// the first process of its container, that process becomes a child of
    /// the agent when its worker exits. After a kill, it stays in the
    /// process table until its parent takes its status. Each entry counts
    /// against the pod's process limit. The agent takes only the children in
    /// the worker's process group: no other worker, and no process that an
    /// inline task started. Where another process adopts orphans, the agent
    /// has no such child, and this returns at once.
    async fn reap_group(group: u32) {
        if group == 0 {
            return;
        }
        for _ in 0..25 {
            // SAFETY: `waitpid` with a negative pid takes a dead child of
            // that process group; no status is wanted.
            let got = unsafe {
                libc::waitpid(-(group as libc::pid_t), std::ptr::null_mut(), libc::WNOHANG)
            };
            match got {
                // One taken: look for the next.
                n if n > 0 => {}
                // Children of the group are still on their way out.
                0 => tokio::time::sleep(Duration::from_millis(20)).await,
                // No child in that group (left).
                _ => break,
            }
        }
    }

    /// A name for a worker directory: unique in this agent.
    fn uuid_like() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!(
            "{}-{}-{}",
            std::process::id(),
            nanos,
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }
}

#[cfg(unix)]
pub(crate) use spawn::{run_in_worker, run_reactor_worker};

// ────────────────────────────────────────────────────────────────────
// The worker side
// ────────────────────────────────────────────────────────────────────

/// The scheduling priority of a worker (`nice`). The agent stays at 0, so a
/// task that uses all the CPU does not hold back the agent's heartbeat.
#[cfg(unix)]
const WORKER_NICE: libc::c_int = 5;

/// Makes this process non-dumpable (CLOACINA-T-1252). Then Linux closes the
/// ways into this process to the other processes of the same user, and to
/// the agent's workers. The ways in are `/proc/<pid>/mem`, `environ`, `fd/`,
/// `maps`, `ptrace` and `process_vm_readv`. Only a process with
/// `CAP_SYS_PTRACE` passes.
///
/// The agent calls it first in `main`, before it takes its key out of the
/// environment. A worker calls it before it reads a job, so one worker cannot
/// read the secrets of another. Side effects: no core dump, and root becomes
/// the owner of the process's own `/proc/<pid>` files. The world-readable
/// ones (`stat`, `status`, `cgroup`), which the watchdog reads, stay
/// readable. Write a file that only the owner can write, such as
/// `oom_score_adj`, before the call.
#[cfg(target_os = "linux")]
pub(crate) fn refuse_same_user_access() -> std::io::Result<()> {
    // SAFETY: `prctl` with integer arguments; no pointer is passed.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Sets `no_new_privs` on this process (CLOACINA-T-1255). From then on, an
/// `execve` of this process or of a process it starts grants no privilege.
/// The kernel ignores setuid and setgid bits and file capabilities. Nothing
/// can clear the flag. The agent calls it first at
/// start (CLOACINA-T-1265), and a worker calls it again before it reads a
/// job.
#[cfg(target_os = "linux")]
pub(crate) fn refuse_privilege_gain() -> std::io::Result<()> {
    // SAFETY: `prctl` with integer arguments; no pointer is passed.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The entry of the agent binary in worker mode. Reads a job from stdin,
/// runs it, and writes the outcome to the result pipe. Then waits for the
/// next job: the agent sends only a job of the same key (CLOACINA-T-1126).
/// Ends when stdin closes.
#[cfg(unix)]
pub fn worker_main() -> ! {
    use std::io::{BufRead, Write};
    use std::os::fd::FromRawFd;

    fn fail(what: &str) -> ! {
        eprintln!("cloacina-agent worker: {what}");
        std::process::exit(2)
    }
    let Some(result_fd) = std::env::var(RESULT_FD_ENV)
        .ok()
        .and_then(|v| v.parse::<libc::c_int>().ok())
    else {
        fail("no result pipe: this mode is started by the agent, not by hand")
    };
    // SAFETY: the agent passed this descriptor for the worker's use; nothing
    // else in this process owns it. `fcntl` keeps it out of the processes the
    // task starts.
    let result = unsafe {
        libc::fcntl(result_fd, libc::F_SETFD, libc::FD_CLOEXEC);
        std::fs::File::from_raw_fd(result_fd)
    };

    // The kernel picks a worker, not the agent, when the pod is out of
    // memory; and the agent gets the CPU before its workers do. The score is
    // written before the process turns non-dumpable: the file is root-owned
    // after.
    // Without the score, the worker runs: the line on stderr is in the agent's
    // log (CLOACINA-T-1581).
    #[cfg(target_os = "linux")]
    if let Err(e) = std::fs::write("/proc/self/oom_score_adj", "1000") {
        eprintln!(
            "cloacina-agent worker: write oom_score_adj: {e}; out of memory, the kernel can pick \
             the agent before this worker"
        );
    }
    // SAFETY: `setpriority` has no memory-safety preconditions.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, WORKER_NICE);
    }
    // Before any job with secrets arrives: other workers of the agent, and
    // what their tasks start, cannot read this one (CLOACINA-T-1252).
    #[cfg(target_os = "linux")]
    if let Err(e) = refuse_same_user_access() {
        fail(&format!("make the worker non-dumpable: {e}"));
    }
    // Before any job: no program the task starts gains privileges through a
    // setuid or setgid bit or file capabilities. Kubernetes sets the same for
    // agent pods (`allowPrivilegeEscalation: false`); this covers Docker and
    // agents started by hand (CLOACINA-T-1255).
    #[cfg(target_os = "linux")]
    if let Err(e) = refuse_privilege_gain() {
        fail(&format!("set no_new_privs in the worker: {e}"));
    }

    // The jobs come on stdin, one line each, read on a thread of their own.
    // stdin closes when the agent is gone, or when the agent retires this
    // worker: end this worker and what its jobs started.
    let (job_tx, job_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        loop {
            let mut line = String::new();
            match stdin.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if job_tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
        // SAFETY: `killpg` has no memory-safety preconditions. The worker
        // leads its own process group.
        unsafe {
            libc::killpg(libc::getpgrp(), libc::SIGKILL);
        }
    });

    let write_event = |event: &WorkerEvent| {
        if let Ok(mut text) = serde_json::to_string(event) {
            text.push('\n');
            let mut pipe = &result;
            let _ = pipe.write_all(text.as_bytes());
            let _ = pipe.flush();
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => fail(&format!("build the tokio runtime: {e}")),
    };
    let mut first = true;
    loop {
        let Ok(line) = job_rx.recv() else {
            // The reader is ending this process.
            std::process::exit(0)
        };
        let parsed = serde_json::from_str::<WorkerInput>(&line);
        // The line holds the job's secrets: do not keep it.
        let mut bytes = line.into_bytes();
        bytes.iter_mut().for_each(|b| *b = 0);
        drop(bytes);
        let job = match parsed {
            Ok(job) => job,
            Err(e) => fail(&format!("the job on stdin does not parse: {e}")),
        };
        if first {
            first = false;
            let _ = cloacina::cloacina_workflow_plugin::unpack_limit::set_max_unpacked_bytes(
                job.max_unpacked_bytes(),
            );
            let log_format = job.log_format().parse().unwrap_or(LogFormat::Text);
            runtime.block_on(async {
                let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
                let filter = cloacina::logging::env_filter_from_env();
                let _ = match log_format {
                    // CLOACINA-T-1168: colour from this worker's own stdout.
                    LogFormat::Text => tracing_subscriber::fmt()
                        .with_ansi(crate::text_log_ansi())
                        .with_env_filter(filter)
                        .try_init(),
                    LogFormat::Json => tracing_subscriber::fmt()
                        .json()
                        .with_env_filter(filter)
                        .try_init(),
                };
                cloacina_python::install();
            });
            // CLOACINA-T-1398: the agent's extra CA bundle, by its path.
            // After the crypto provider: fidius builds a rustls config.
            if let Err(e) = cloacina::registry::loader::extra_ca::install_from_env() {
                fail(&format!(
                    "{}: {e}",
                    cloacina::registry::loader::extra_ca::EXTRA_CA_BUNDLE_ENV
                ));
            }
        }
        // CLOACINA-T-1318: a reactor runs until the agent ends this worker.
        // The lines that follow its job on stdin are its control lines.
        let job = match job {
            WorkerInput::Reactor(job) => {
                let outcome =
                    runtime.block_on(crate::reactor::run_reactor_job(job, &write_event, job_rx));
                write_event(&WorkerEvent::Done {
                    outcome,
                    reusable: false,
                });
                std::process::exit(1)
            }
            job => job,
        };
        #[cfg(target_os = "linux")]
        limit_cpu_for_job(cpu_allowance(job.info().timeout_seconds));

        let output_end = job.output_end().map(str::to_string);
        // CLOACINA-T-1126: what a job could leave for the next one.
        let env_before = environment();
        let (outcome, calls_stopped) = runtime.block_on(async {
            let started = || write_event(&WorkerEvent::Started);
            match job {
                // CLOACINA-T-1310: the worker holds a task to its time limit
                // itself: the dropped call stops the task at its next await,
                // and the worker can take the next job. The agent's kill
                // stays for a task stuck in code that does not await.
                WorkerInput::Task(job) => {
                    let limit = Duration::from_secs(u64::from(job.packet.timeout_seconds.max(1)));
                    let outcome = crate::jobs::work::run_job(job, Some(limit), started).await;
                    let stopped =
                        cloacina::task_logs::wait_for_dropped_calls(DROPPED_CALL_WAIT).await;
                    (outcome, stopped)
                }
                WorkerInput::Poll(job) => (
                    crate::jobs::poll::run_poll_job(job, None, started).await,
                    true,
                ),
                WorkerInput::Reactor(_) => unreachable!("a reactor job does not return"),
            }
        });
        // A dropped call whose code still runs (stuck in code that does not
        // await) ends the worker: the agent retires it and kills its process
        // group (CLOACINA-A-0021).
        let reusable = environment() == env_before && !has_live_children() && calls_stopped;
        // CLOACINA-T-1091: what the task wrote goes out first, then the end
        // line of its output, then the result.
        if let Some(end_line) = &output_end {
            end_output(end_line);
        }
        write_event(&WorkerEvent::Done { outcome, reusable });
    }
}

/// Flushes what the job wrote on stdout and stderr (Rust and C buffers), then
/// writes the job's end line on stdout (CLOACINA-T-1091). Python writes
/// unbuffered: the agent starts the worker with `PYTHONUNBUFFERED=1`.
#[cfg(unix)]
fn end_output(end_line: &str) {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    // SAFETY: `fflush(NULL)` flushes every C output stream; no pointer is
    // read.
    unsafe {
        libc::fflush(std::ptr::null_mut());
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{end_line}");
    let _ = out.flush();
}

/// The environment of this process, to compare before and after a job.
#[cfg(unix)]
fn environment() -> BTreeMap<std::ffi::OsString, std::ffi::OsString> {
    std::env::vars_os().collect()
}

/// Whether a process that this worker started still runs. On the way, the
/// function takes the children that ended out of the process table.
#[cfg(unix)]
fn has_live_children() -> bool {
    loop {
        // SAFETY: `waitpid` for any child, no status wanted, no blocking.
        let got = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
        match got {
            // One that ended: look again.
            n if n > 0 => {}
            // Children, none of which has ended.
            0 => return true,
            // No children.
            _ => return false,
        }
    }
}

/// Sets the soft CPU-time limit of this worker to what it used so far plus
/// the allowance of one job (CLOACINA-T-1126). The hard limit stays.
#[cfg(target_os = "linux")]
fn limit_cpu_for_job(allowance_s: u64) {
    // SAFETY: `getrusage` and `getrlimit` write one struct each to the
    // pointer; `setrlimit` reads one.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) != 0 {
            return;
        }
        let used = (usage.ru_utime.tv_sec.max(0) + usage.ru_stime.tv_sec.max(0)) as u64 + 1;
        let mut own = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_CPU, &mut own) != 0 {
            return;
        }
        let soft = used.saturating_add(allowance_s).min(own.rlim_max);
        let limit = libc::rlimit {
            rlim_cur: soft,
            rlim_max: own.rlim_max,
        };
        libc::setrlimit(libc::RLIMIT_CPU, &limit);
    }
}

#[cfg(test)]
pub(crate) mod tests;
