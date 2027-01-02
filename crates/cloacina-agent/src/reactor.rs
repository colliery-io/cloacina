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

//! A reactor that runs on this agent (CLOACINA-T-1318, CLOACINA-A-0024).
//!
//! The server sends a [`ReactorStartPacket`]. The agent starts one worker
//! process for the reactor: the event-fed graph runner. The worker holds the
//! accumulators, the reactor and the graphs bound to it, while the reactor
//! runs here. For that time the reactor holds one slot of the agent. The push
//! of its start stays in work, so the heartbeat renews the lease of the
//! start's outbox row.
//!
//! **In the worker** ([`run_reactor_job`]): the worker loads the packages as
//! a daemon loads them, into a scheduler with an in-memory state store. After
//! a write of the state, the worker writes all the state on its result pipe
//! as one checkpoint. In a burst, it writes at most one checkpoint every
//! [`CHECKPOINT_INTERVAL`]. The lines that follow the job on stdin are
//! [`ReactorControl`] lines.
//!
//! **Injected events** (CLOACINA-T-1320): an event for an accumulator of the
//! reactor comes as a push of its own. The agent hands it to the worker and
//! keeps it until the server stores a checkpoint that covers it. Then the
//! agent acks the push. A new worker of the reactor gets the events that no
//! checkpoint covers yet, in their order.
//!
//! A checkpoint covers an event when two things are true. Its accumulator
//! has taken it all the way. The reactor has persisted with each boundary
//! that the accumulators sent before: the worker puts a barrier on the
//! reactor's boundary channel before each checkpoint.
//!
//! **In the agent** ([`spawn_reactor_runner`]): the worker has no time limit
//! and no CPU limit. The memory watchdog holds it to the packet's request,
//! else to the default share. When a worker exits, the agent starts a new
//! one from the last checkpoint, after a backoff. Until the new worker
//! reports, the agent reports the reactor as failed, with the reason and the
//! time of the next try (CLOACINA-T-1736). A stop (a cancel packet of
//! the start's [`ReactorStartPacket::stop_id`]) ends the worker, acks the
//! start and frees the slot.
//!
//! **Checkpoints** (CLOACINA-T-1319): the start carries the last checkpoint
//! that the server stored, and the first worker starts from it. The agent
//! sends each checkpoint of the worker on its delivery socket, with the
//! firings since the checkpoint before. The server answers on the same
//! socket. It stores a checkpoint only from the owner at the current epoch.
//!
//! When the server answers that the agent is not the owner, the agent stops
//! the reactor. When a checkpoint gets no answer, the agent sends it again,
//! with the newest state each time. This occurs when the socket closed, or
//! the server could not store the checkpoint.
//!
//! **Size limits** (CLOACINA-T-1327): the start carries the server's limits,
//! and the worker applies them. An accumulator drops a value over the value
//! limit. The worker does not write a checkpoint over the maximum size. Then
//! the reactor continues, and its report shows it as degraded. The agent
//! does not ack the events that the checkpoint covers. The firings wait in
//! the worker for the next checkpoint that the worker writes.
//!
//! **Metrics** (CLOACINA-T-1367): the worker's recorder keeps what the
//! reactor's code records. With its report, the worker writes what changed
//! since the report before. The agent sends it on its delivery socket one
//! time, and the server records it as its own metrics. While the agent has
//! no open socket, it adds up what the worker writes, within the bounds of one
//! frame. It sends the sum with the next frame.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use cloacina::computation_graph::packaging_bridge;
use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::delivery::{ClientMessage, DELIVERY_PROTOCOL_VERSION};
use cloacina::fleet::ReactorStartPacket;
use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
use cloacina::reactor::limits::CheckpointWatch;
use cloacina::reactor::metrics_relay::{MetricsDelta, RelayRecorder};
use cloacina::reactor::report::{RunnerFailure, RunnerReport};
use cloacina::reactor::state_store::{FiringRecord, MemoryStateStore, SourceTaken, StateSnapshot};
use cloacina_fleet_protocol::{AgentOutcome, FailureClassification};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use crate::packages::cache::prepare_package;
use crate::packages::providers::use_providers;
use crate::session::ApiKey;
use crate::session::push::{finish_and_ack, make_ack, push_registry};
use crate::worker::{self, PreparedPackage, Providers, WorkerEvent};

/// The least time between two checkpoints of one reactor.
pub(crate) const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(500);

/// The first wait before the agent starts a reactor's worker again, and the
/// longest wait.
const RESTART_BACKOFF: Duration = Duration::from_secs(1);
const RESTART_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// The longest wait when the worker had its packages and did not load the
/// reactor (CLOACINA-T-1736). The next try has the same packages, and an
/// import of a Python package costs a full interpreter start. A new version
/// of a package comes as a new start, which does not wait.
const LOAD_BACKOFF_MAX: Duration = Duration::from_secs(300);

/// A worker that ran this long starts again with the first backoff.
const STABLE_RUN: Duration = Duration::from_secs(60);

/// The job line of a reactor's worker.
#[derive(Serialize, Deserialize)]
pub(crate) struct ReactorJob {
    pub packet: ReactorStartPacket,
    /// The fetched files of each package of the packet, in its order.
    pub packages: Vec<PreparedPackage>,
    pub work_dir: PathBuf,
    pub log_format: String,
    pub max_unpacked_bytes: u64,
    /// The checkpoint to start from: the base64 of a [`StateSnapshot`].
    #[serde(default)]
    pub checkpoint: Option<String>,
    /// Tests: run the packet's graphs with a function of the test, not with
    /// a package library.
    #[cfg(test)]
    #[serde(default)]
    pub test_graph: bool,
}

/// A line the agent writes to a reactor's worker after its job.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "control", rename_all = "snake_case")]
pub(crate) enum ReactorControl {
    /// An event for an accumulator of the reactor. `data` is base64. `id`
    /// is the push the event came in, when the agent acks it after a stored
    /// checkpoint covers it.
    Event {
        accumulator: String,
        data: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<i64>,
    },
    /// A command for the reactor: fire, pause or resume (CLOACINA-T-1321).
    Command {
        command: cloacina::reactor::runtime::ReactorCommand,
    },
    /// The server stored the checkpoint the worker named `mark`
    /// (CLOACINA-T-1323): the worker tells its stream sources what the
    /// checkpoint covers.
    Stored { mark: u64 },
}

/// What a reactor's worker says to its agent.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RunnerEvent {
    /// The worker loaded the packages and the reactor runs.
    Started,
    /// What the reactor API shows of the reactor: the JSON of a report.
    Status(String),
    /// What the worker recorded as metrics since the event before.
    Metrics(MetricsDelta),
    /// All the state of the reactor and its accumulators, and the firings
    /// since the checkpoint before.
    Checkpoint {
        version: u64,
        state: String,
        firings: Vec<FiringRecord>,
        /// The pushes of the injected events the checkpoint covers.
        covered: Vec<i64>,
        /// The worker's name for the checkpoint.
        mark: u64,
    },
}

/// How a reactor's worker ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunnerEnd {
    /// The agent stopped it: a stop of the server, or the agent's drain.
    Stopped,
    /// The worker exited, the agent killed it over its memory limit, or it
    /// could not load.
    Exited(String),
}

// ────────────────────────────────────────────────────────────────────
// In the worker
// ────────────────────────────────────────────────────────────────────

fn load_failure(message: String) -> AgentOutcome {
    AgentOutcome::Failure {
        message,
        classification: FailureClassification::Validation,
        retry_hint: None,
    }
}

/// The state store of a reactor's worker: the checkpoint of the job when it
/// has one (base64 of a state snapshot), else an empty store.
fn restore_store(checkpoint: Option<&str>) -> Result<Arc<MemoryStateStore>, String> {
    match checkpoint {
        Some(text) => BASE64
            .decode(text)
            .map_err(|e| format!("the checkpoint is not base64: {e}"))
            .and_then(|bytes| StateSnapshot::from_bytes(&bytes))
            .map(MemoryStateStore::restored),
        None => Ok(MemoryStateStore::new()),
    }
}

/// Loads each package of the job into the scheduler, in order. The error
/// names the reactor and the package.
async fn load_parts(job: &ReactorJob, scheduler: &ComputationGraphScheduler) -> Result<(), String> {
    let packet = &job.packet;
    if packet.packages.len() != job.packages.len() {
        return Err("the reactor job does not have the files of each package".into());
    }
    // CLOACINA-T-1796: the reactor fires when the graph of each package is
    // bound.
    let _hold = scheduler.hold_first_fires(packet.tenant_id.as_deref());
    for (part, package) in packet.packages.iter().zip(&job.packages) {
        if let Err(e) = load_part(job, part, package, scheduler).await {
            return Err(format!(
                "reactor '{}': package '{}': {e}",
                packet.reactor_name, part.package_name
            ));
        }
    }
    Ok(())
}

/// Reads the control lines on a thread and applies them in order. Gives
/// the notice that the function sends after each line.
fn apply_control_lines(
    control: std::sync::mpsc::Receiver<String>,
    registry: EndpointRegistry,
    tenant: Option<String>,
    reactor_name: String,
    handed: Arc<Mutex<Handed>>,
) -> Arc<tokio::sync::Notify> {
    let (control_tx, mut control_rx) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        while let Ok(line) = control.recv() {
            if control_tx.send(line).is_err() {
                break;
            }
        }
    });
    let kick = Arc::new(tokio::sync::Notify::new());
    let notice = kick.clone();
    tokio::spawn(async move {
        while let Some(line) = control_rx.recv().await {
            apply_control(&registry, tenant.as_deref(), &reactor_name, &line, &handed).await;
            notice.notify_one();
        }
    });
    kick
}

/// Logs that the reactor of `packet` runs, and if it has a restored state.
fn log_runs(packet: &ReactorStartPacket, restored: bool) {
    info!(
        reactor = %packet.reactor_name,
        epoch = packet.epoch,
        restored,
        "the reactor runs"
    );
}

/// Asks the reactors to persist with the boundaries of the events taken so
/// far. Gives false, and logs it, when they did not: then the checkpoint
/// covers no injected event.
async fn persist_barrier(scheduler: &ComputationGraphScheduler, reactor_name: &str) -> bool {
    match scheduler.persist_barrier(BARRIER_WAIT).await {
        Ok(()) => true,
        Err(e) => {
            warn!(reactor = %reactor_name, "no injected event is covered by this checkpoint: {e}");
            false
        }
    }
}

/// The bytes of a checkpoint, when the limits allow it. A checkpoint that
/// does not serialize goes to the log.
fn checkpoint_bytes(
    snapshot: &StateSnapshot,
    watch: &mut CheckpointWatch,
    reactor_name: &str,
) -> Option<Vec<u8>> {
    match snapshot.to_bytes() {
        Ok(bytes) if watch.allows(snapshot, bytes.len()) => Some(bytes),
        Ok(_) => None,
        Err(e) => {
            warn!(reactor = %reactor_name, "{e}");
            None
        }
    }
}

/// Loads the reactor of the job and runs it. Returns only when the worker
/// cannot load the reactor. Else the agent ends this process.
pub(crate) async fn run_reactor_job(
    job: ReactorJob,
    write_event: &dyn Fn(&WorkerEvent),
    control: std::sync::mpsc::Receiver<String>,
) -> AgentOutcome {
    let packet = &job.packet;
    let tenant = packet.tenant_id.clone();
    // CLOACINA-T-1367: what the reactor's code records as metrics from here
    // on goes to the server with the worker's reports.
    let relay = match RelayRecorder::install(&packet.reactor_name) {
        Ok(relay) => relay,
        Err(e) => return load_failure(e),
    };
    let store = match restore_store(job.checkpoint.as_deref()) {
        Ok(store) => store,
        Err(e) => return load_failure(e),
    };
    // What the store held before the reactor ran: a write since then (the
    // firing of a restored reactor, at its start) is in the first checkpoint.
    let loaded_version = store.version();
    let registry = EndpointRegistry::new();
    // CLOACINA-T-1327: the size limits of the start.
    let scheduler = ComputationGraphScheduler::new(registry.clone())
        .with_state_store(store.clone().into(), tenant.as_deref())
        .with_limits(packet.limits);

    if let Err(e) = load_parts(&job, &scheduler).await {
        return load_failure(e);
    }
    log_runs(packet, job.checkpoint.is_some());
    write_event(&WorkerEvent::Started);

    let handed = Arc::new(Mutex::new(Handed::default()));
    let kick = apply_control_lines(
        control,
        registry.clone(),
        tenant.clone(),
        packet.reactor_name.clone(),
        handed.clone(),
    );

    // The checkpoints: after a write of the state or an injected event, all
    // the state at once, and no sooner than the interval after the one
    // before.
    let mut sent_version = loaded_version;
    let mut last_sent: Option<Instant> = None;
    // CLOACINA-T-1323: the name of each checkpoint of this worker. The high
    // half is this worker's own, so an answer to a checkpoint of a worker
    // before it names nothing here.
    let run = u64::from(std::process::id()) << 32;
    let mut written: u64 = 0;
    // CLOACINA-T-1321: what the reactor API shows, when it changes, and at
    // least every `STATUS_REFRESH`.
    let mut status = StatusReporter::new(relay);
    let mut status_tick = tokio::time::interval(STATUS_INTERVAL);
    // CLOACINA-T-1327: the size of each checkpoint against the limits, and
    // the pushes of the events covered by a checkpoint that was not sent.
    let mut watch = CheckpointWatch::new(packet.limits, &packet.reactor_name);
    let mut covered: Vec<i64> = Vec::new();
    status
        .report(
            &scheduler,
            &registry,
            tenant.as_deref(),
            &watch,
            write_event,
        )
        .await;
    loop {
        let waiting = handed.lock().expect("handed lock").has_waiting();
        if store.version() == sent_version && !waiting {
            tokio::select! {
                () = store.changed() => {}
                () = kick.notified() => {}
                _ = status_tick.tick() => {
                    status
                        .report(&scheduler, &registry, tenant.as_deref(), &watch, write_event)
                        .await;
                }
            }
            // A wake with nothing new: wait again, take no checkpoint.
            let waiting = handed.lock().expect("handed lock").has_waiting();
            if store.version() == sent_version && !waiting {
                continue;
            }
        }
        if let Some(at) = last_sent {
            let since = at.elapsed();
            if since < CHECKPOINT_INTERVAL {
                tokio::time::sleep(CHECKPOINT_INTERVAL - since).await;
            }
        }
        // What each accumulator has taken all the way, read before the
        // barrier: the reactor then persists with the boundaries of those
        // events, and the snapshot after it covers them.
        let consumed = store.consumed();
        let sources = store.sources();
        let persisted = persist_barrier(&scheduler, &packet.reactor_name).await;
        let (version, snapshot) = store.snapshot();
        written += 1;
        let mark = run | (written & u64::from(u32::MAX));
        let newly_covered = if persisted {
            handed.lock().expect("handed lock").take_covered(&consumed)
        } else {
            Vec::new()
        };
        if version == sent_version && newly_covered.is_empty() {
            // Events still on their way through an accumulator.
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        }
        covered.extend(newly_covered);
        // CLOACINA-T-1327: a checkpoint over the maximum is not sent.
        // The events it covers and the firings wait for one that is.
        if let Some(bytes) = checkpoint_bytes(&snapshot, &mut watch, &packet.reactor_name) {
            // The stream sources are told when this checkpoint is stored.
            if persisted && !sources.is_empty() {
                handed
                    .lock()
                    .expect("handed lock")
                    .sources
                    .push_back((mark, sources));
            }
            write_event(&WorkerEvent::Checkpoint {
                version,
                state: BASE64.encode(bytes),
                firings: store.take_firings(),
                covered: std::mem::take(&mut covered),
                mark,
            });
        }
        sent_version = version;
        last_sent = Some(Instant::now());
        status
            .report(
                &scheduler,
                &registry,
                tenant.as_deref(),
                &watch,
                write_event,
            )
            .await;
    }
}

/// How often the worker looks whether its report changed, and after how
/// long it sends an unchanged one again.
const STATUS_INTERVAL: Duration = Duration::from_secs(2);
const STATUS_REFRESH: Duration = cloacina::reactor::report::REPORT_REFRESH;

/// The least time between two metrics events of a worker (CLOACINA-T-1367).
const METRICS_INTERVAL: Duration = Duration::from_secs(1);

/// Writes the worker's report when it changed, and its metrics.
struct StatusReporter {
    last: String,
    at: Option<Instant>,
    relay: RelayRecorder,
    metrics_at: Option<Instant>,
}

impl StatusReporter {
    fn new(relay: RelayRecorder) -> Self {
        StatusReporter {
            last: String::new(),
            at: None,
            relay,
            metrics_at: None,
        }
    }

    async fn report(
        &mut self,
        scheduler: &ComputationGraphScheduler,
        registry: &EndpointRegistry,
        tenant: Option<&str>,
        watch: &CheckpointWatch,
        write_event: &dyn Fn(&WorkerEvent),
    ) {
        // CLOACINA-T-1367: what was recorded since the event before.
        if self
            .metrics_at
            .is_none_or(|at| at.elapsed() >= METRICS_INTERVAL)
        {
            let delta = self.relay.drain();
            if !delta.is_empty() {
                write_event(&WorkerEvent::Metrics { delta });
            }
            self.metrics_at = Some(Instant::now());
        }
        let mut report =
            cloacina::reactor::report::runner_report(scheduler, registry, tenant).await;
        // CLOACINA-T-1327: a reactor whose checkpoint is over the maximum
        // shows as degraded.
        if let Some(over) = watch.over_max() {
            report.mark_checkpoint_over_max(over);
        }
        let Ok(text) = serde_json::to_string(&report) else {
            return;
        };
        let stale = self.at.is_none_or(|at| at.elapsed() >= STATUS_REFRESH);
        if text != self.last || stale {
            write_event(&WorkerEvent::Status {
                report: text.clone(),
            });
            self.last = text;
            self.at = Some(Instant::now());
        }
    }
}

/// How long the worker waits for the reactor to reach a persist barrier.
const BARRIER_WAIT: Duration = Duration::from_secs(5);

/// The injected events the worker handed to the accumulators.
#[derive(Default)]
struct Handed {
    /// By accumulator: how many events the worker handed to it.
    count: HashMap<String, u64>,
    /// The events no checkpoint covers yet: the accumulator, the event's
    /// number for that accumulator, and its push.
    waiting: Vec<(String, u64, i64)>,
    /// The pushes of events that no accumulator of the reactor can take. The
    /// next checkpoint covers them, so the agent acks them and the server
    /// does not send them again.
    undeliverable: Vec<i64>,
    /// By checkpoint, oldest first: what each stream source had taken all
    /// the way before it (CLOACINA-T-1323). The worker tells the sources when
    /// the server stores that checkpoint or a later one.
    sources: std::collections::VecDeque<(u64, Vec<SourceTaken>)>,
}

impl Handed {
    fn has_waiting(&self) -> bool {
        !self.waiting.is_empty() || !self.undeliverable.is_empty()
    }

    /// The server stored the checkpoint `mark`: tells the stream sources what
    /// it covers. A mark that this worker did not write names nothing.
    fn stored(&mut self, mark: u64) {
        let Some(at) = self.sources.iter().position(|(m, _)| *m == mark) else {
            return;
        };
        if let Some((_, sources)) = self.sources.drain(..=at).next_back() {
            for source in sources {
                source.durable();
            }
        }
    }

    /// Takes the pushes of the events that the accumulators have taken all
    /// the way, by `consumed`.
    fn take_covered(&mut self, consumed: &HashMap<String, u64>) -> Vec<i64> {
        let mut covered = std::mem::take(&mut self.undeliverable);
        self.waiting.retain(|(accumulator, number, id)| {
            let done = consumed.get(accumulator).copied().unwrap_or(0) >= *number;
            if done {
                covered.push(*id);
            }
            !done
        });
        covered
    }
}

/// Loads what one package gives to the reactor: the reactor's declaration
/// and the graph bound to it.
async fn load_part(
    job: &ReactorJob,
    part: &cloacina::fleet::ReactorPackagePart,
    package: &PreparedPackage,
    scheduler: &ComputationGraphScheduler,
) -> Result<(), String> {
    let packet = &job.packet;
    let tenant = packet.tenant_id.clone();
    if part.language.as_deref() == Some("python") {
        return load_python_part(job, part, package, scheduler).await;
    }
    let providers = match &package.providers {
        Providers::Staged(root) => Some(root.as_path()),
        Providers::None => None,
        Providers::Failed(e) => return Err(format!("its providers could not be fetched: {e}")),
    };
    // The reactor the graph binds to loads with the graph's input strategy.
    let graph_reactor = part.graph.as_ref().and_then(|graph| {
        graph.trigger_reactor.as_deref().map(|reactor| {
            (
                reactor,
                packaging_bridge::input_strategy_named(&graph.input_strategy),
            )
        })
    });
    #[cfg(test)]
    let test_graph = job.test_graph;
    #[cfg(not(test))]
    let test_graph = false;
    // The package library is opened one time, for the graph and for the poll
    // functions of the polling accumulators (CLOACINA-T-1378).
    let polls = packaging_bridge::declares_polling_accumulator(
        part.reactor.as_slice(),
        part.graph.as_ref(),
        &part.accumulator_overrides,
    );
    let library = if (part.graph.is_some() || polls) && !test_graph {
        let library = package
            .library
            .as_ref()
            .ok_or("the package has no library")?;
        let bytes = tokio::fs::read(library)
            .await
            .map_err(|e| format!("read the library {library:?}: {e}"))?;
        let plugin = packaging_bridge::LoadedGraphPlugin::load(&bytes)
            .map_err(|e| format!("the package library cannot be opened: {e}"))?;
        Some(Arc::new(plugin))
    } else {
        None
    };
    if let Some(reactor) = &part.reactor {
        packaging_bridge::dispatch_package_reactors_from_library(
            std::slice::from_ref(reactor),
            scheduler,
            &part.accumulator_overrides,
            tenant.clone(),
            providers,
            graph_reactor,
            library.as_ref(),
        )
        .await?;
    }
    if let Some(graph) = &part.graph {
        let mut declaration = match library {
            Some(library) => packaging_bridge::declaration_from_plugin(graph, library, providers)?,
            None => {
                #[cfg(test)]
                {
                    tests::test_declaration(graph)?
                }
                #[cfg(not(test))]
                {
                    unreachable!("a graph of a package runs in the package library")
                }
            }
        };
        declaration.tenant_id = tenant;
        scheduler.load_graph_in(declaration, providers).await?;
    }
    Ok(())
}

/// Loads what a Python package gives to the reactor (CLOACINA-T-1322), as a
/// daemon loads it. The worker imports the package one time, with its
/// vendored set. Then it loads the reactor from the stored document, and the
/// graph from the import. A package can give the reactor with no graph: the
/// workflows of other packages subscribe to it (CLOACINA-T-1736). A Python
/// polling accumulator polls in this worker, next to its accumulator.
async fn load_python_part(
    job: &ReactorJob,
    part: &cloacina::fleet::ReactorPackagePart,
    package: &PreparedPackage,
    scheduler: &ComputationGraphScheduler,
) -> Result<(), String> {
    let packet = &job.packet;
    let tenant = packet.tenant_id.clone();
    let archive_path = package
        .source_archive
        .as_ref()
        .ok_or("the package has no fetched source archive")?;
    let archive = tokio::fs::read(archive_path)
        .await
        .map_err(|e| format!("read the source archive {archive_path:?}: {e}"))?;
    let vendored_set = match &package.vendored_set {
        Some(path) => Some(
            tokio::fs::read(path)
                .await
                .map_err(|e| format!("read the vendored dependencies {path:?}: {e}"))?,
        ),
        None => None,
    };
    use_providers(&package.providers)?;
    let providers = match &package.providers {
        Providers::Staged(root) => Some(root.clone()),
        _ => None,
    };
    let python =
        cloacina::python_runtime::python_runtime().ok_or("no Python runtime in this worker")?;
    let staging = job.work_dir.join(format!("pysrc-{}", package.digest));
    tokio::fs::create_dir_all(&staging)
        .await
        .map_err(|e| format!("create the Python staging directory {staging:?}: {e}"))?;
    let import_tenant = tenant.clone().unwrap_or_else(|| "public".to_string());
    // The import's registrations go to a runtime of this load.
    let runtime = Arc::new(cloacina::Runtime::empty());
    let declaration = match &part.graph {
        Some(graph) => {
            let entry_module = part
                .entry_module
                .clone()
                .ok_or("the Python package names no entry module")?;
            let graph_name = graph.graph_name.clone();
            let overrides = part.accumulator_overrides.clone();
            let mut declaration = tokio::task::spawn_blocking(move || {
                python.load_cg_package(
                    &archive,
                    vendored_set.as_deref(),
                    &staging,
                    &import_tenant,
                    &graph_name,
                    &entry_module,
                    &overrides,
                    &runtime,
                )
            })
            .await
            .map_err(|e| format!("the Python import ended abnormally: {e}"))??
            .ok_or_else(|| {
                format!(
                    "the import registered no computation graph named '{}'",
                    graph.graph_name
                )
            })?;
            // The stored document has the manifest's input strategy applied.
            declaration.reactor.strategy =
                packaging_bridge::input_strategy_named(&graph.input_strategy);
            Some(declaration)
        }
        // The reactor comes from the stored document. The import gives the
        // poll functions of its polling accumulators.
        None => {
            tokio::task::spawn_blocking(move || {
                python
                    .load_workflow_package(
                        &archive,
                        vendored_set.as_deref(),
                        &staging,
                        &import_tenant,
                        &runtime,
                    )
                    .map(drop)
            })
            .await
            .map_err(|e| format!("the Python import ended abnormally: {e}"))??;
            None
        }
    };
    let graph_reactor = declaration.as_ref().and_then(|declaration| {
        declaration
            .reactor_name
            .clone()
            .map(|name| (name, declaration.reactor.strategy.clone()))
    });
    if let Some(reactor) = &part.reactor {
        packaging_bridge::dispatch_package_reactors_into_scheduler_in(
            std::slice::from_ref(reactor),
            scheduler,
            &part.accumulator_overrides,
            tenant.clone(),
            providers.as_deref(),
            graph_reactor
                .as_ref()
                .map(|(name, strategy)| (name.as_str(), strategy.clone())),
        )
        .await?;
    }
    if let Some(mut declaration) = declaration {
        declaration.tenant_id = tenant;
        scheduler
            .load_graph_in(declaration, providers.as_deref())
            .await?;
    }
    Ok(())
}

// Cognitive complexity 37 (limit 25), 16 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn apply_control(
    registry: &EndpointRegistry,
    tenant: Option<&str>,
    reactor: &str,
    line: &str,
    handed: &Mutex<Handed>,
) {
    use cloacina::reactor::runtime::ManualCommand;
    use cloacina::reactor::runtime::ReactorCommand;
    let scope = EndpointScope::of(tenant);
    match serde_json::from_str::<ReactorControl>(line) {
        Ok(ReactorControl::Command { command }) => {
            let done = match command {
                ReactorCommand::ForceFire => registry
                    .send_to_reactor(reactor, scope, ManualCommand::ForceFire)
                    .await
                    .map_err(|e| e.to_string()),
                ReactorCommand::FireWith { cache } => {
                    let mut inputs = cloacina::computation_graph::InputCache::new();
                    for (source, bytes) in cache {
                        inputs.update(cloacina::computation_graph::SourceName::new(&source), bytes);
                    }
                    registry
                        .send_to_reactor(reactor, scope, ManualCommand::FireWith(inputs))
                        .await
                        .map_err(|e| e.to_string())
                }
                ReactorCommand::Pause | ReactorCommand::Resume => {
                    match registry.get_reactor_handle(reactor, scope).await {
                        Some(handle) => {
                            if matches!(command, ReactorCommand::Pause) {
                                handle.pause();
                            } else {
                                handle.resume();
                            }
                            Ok(())
                        }
                        None => Err("the reactor has no handle".to_string()),
                    }
                }
                // The server answers the state from the worker's report.
                ReactorCommand::GetState => Ok(()),
            };
            if let Err(e) = done {
                warn!(reactor, "the command was not applied: {e}");
            }
        }
        Ok(ReactorControl::Event {
            accumulator,
            data,
            id,
        }) => {
            let taken = match BASE64.decode(&data) {
                // CLOACINA-T-1324: wait for room. An event that a full
                // channel dropped would be acked as if it had fired.
                Ok(bytes) => registry
                    .send_to_accumulator_waiting(&accumulator, EndpointScope::of(tenant), bytes)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
                Err(e) => Err(format!("the event is not base64: {e}")),
            };
            let mut handed = handed.lock().expect("handed lock");
            match taken {
                Ok(()) => {
                    let number = handed.count.entry(accumulator.clone()).or_default();
                    *number += 1;
                    let number = *number;
                    if let Some(id) = id {
                        handed.waiting.push((accumulator, number, id));
                    }
                }
                Err(e) => {
                    warn!(accumulator = %accumulator, "the event was not taken and is dropped: {e}");
                    if let Some(id) = id {
                        handed.undeliverable.push(id);
                    }
                }
            }
        }
        Ok(ReactorControl::Stored { mark }) => handed.lock().expect("handed lock").stored(mark),
        Err(e) => warn!("a control line of the reactor does not parse: {e}"),
    }
}

// ────────────────────────────────────────────────────────────────────
// In the agent
// ────────────────────────────────────────────────────────────────────

/// A reactor this agent runs.
struct Running {
    epoch: i64,
    stop_id: String,
    control: mpsc::UnboundedSender<String>,
    /// The server's answers to the reactor's checkpoints.
    answers: mpsc::UnboundedSender<CheckpointAnswer>,
    /// The injected events no stored checkpoint covers yet.
    unacked: Unacked,
}

/// The injected events of a reactor that no stored checkpoint covers yet,
/// in their order: the push, and the control line of the event.
pub(crate) type Unacked = Arc<Mutex<std::collections::VecDeque<(i64, String)>>>;

/// Hands an event to its reactor. The push stays in work until a stored
/// checkpoint covers the event. When the reactor does not run here yet, the
/// agent keeps the event for [`EARLY_EVENT_WAIT`], for the reactor's start.
/// With no start in that time, the agent lets the push go, and the server
/// sends the event to the reactor's owner. Returns `false` when the event
/// cannot go to the reactor: the agent does not take the push.
pub(crate) fn deliver_event(
    tenant: Option<&str>,
    reactor: &str,
    accumulator: &str,
    data: &str,
    push_id: i64,
) -> bool {
    let key = (tenant.unwrap_or_default().to_string(), reactor.to_string());
    let Ok(line) = serde_json::to_string(&ReactorControl::Event {
        accumulator: accumulator.to_string(),
        data: data.to_string(),
        id: Some(push_id),
    }) else {
        return false;
    };
    let running = runners();
    let Some(runner) = running.get(&key) else {
        // The server moves a reactor's waiting events to its new owner
        // before it sends the start, so an event can come first. It is kept
        // for a short time for the start; with no start it is let go, and
        // the server sends it to the reactor's owner.
        early_events()
            .entry(key.clone())
            .or_default()
            .push((push_id, line));
        tokio::spawn(async move {
            tokio::time::sleep(EARLY_EVENT_WAIT).await;
            let mut early = early_events();
            if let Some(events) = early.get_mut(&key) {
                let before = events.len();
                events.retain(|(id, _)| *id != push_id);
                if events.len() < before {
                    push_registry().abandon(push_id);
                }
                if events.is_empty() {
                    early.remove(&key);
                }
            }
        });
        return true;
    };
    // The list and the channel take the event together: a worker that
    // starts now gets it once, from the list.
    let mut unacked = runner.unacked.lock().expect("unacked lock");
    unacked.push_back((push_id, line.clone()));
    runner.control.send(line).is_ok()
}

/// How long the agent keeps an event for a reactor that it does not run, for
/// the reactor's start.
const EARLY_EVENT_WAIT: Duration = Duration::from_secs(30);

/// By tenant and reactor name: the push and the control line of each event,
/// in their order.
type EarlyEvents = HashMap<(String, String), Vec<(i64, String)>>;

/// The events that came before the start of their reactor.
fn early_events() -> MutexGuard<'static, EarlyEvents> {
    static EARLY: OnceLock<Mutex<EarlyEvents>> = OnceLock::new();
    EARLY
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Hands a command (fire, pause, resume) to its reactor (CLOACINA-T-1321).
/// Returns whether the reactor runs on this agent. The agent does not ack a
/// command for a reactor that does not run here. The server sends it to the
/// reactor's owner.
pub(crate) fn deliver_command(
    tenant: Option<&str>,
    reactor: &str,
    command: cloacina::reactor::runtime::ReactorCommand,
) -> bool {
    let key = (tenant.unwrap_or_default().to_string(), reactor.to_string());
    let Some(line) = command_line(command) else {
        return false;
    };
    runners()
        .get(&key)
        .is_some_and(|runner| runner.control.send(line).is_ok())
}

/// The control line of a command for a reactor's worker.
fn command_line(command: cloacina::reactor::runtime::ReactorCommand) -> Option<String> {
    serde_json::to_string(&ReactorControl::Command { command }).ok()
}

/// Tells the worker of a reactor that the server stored its checkpoint
/// `mark`.
fn tell_stored(tenant: Option<&str>, reactor: &str, mark: u64) {
    let key = (tenant.unwrap_or_default().to_string(), reactor.to_string());
    if let Ok(line) = serde_json::to_string(&ReactorControl::Stored { mark })
        && let Some(runner) = runners().get(&key)
    {
        let _ = runner.control.send(line);
    }
}

/// Acks the push of an event that a stored checkpoint covers.
fn ack_event(push_id: i64) {
    push_registry().finish(push_id);
    if let (Some(out), Ok(ack)) = (socket().as_ref(), make_ack(push_id)) {
        let _ = out.send(Message::Text(ack.into()));
    }
}

/// The reactors this agent runs, by tenant and reactor name.
fn runners() -> MutexGuard<'static, HashMap<(String, String), Running>> {
    static RUNNERS: OnceLock<Mutex<HashMap<(String, String), Running>>> = OnceLock::new();
    RUNNERS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn runner_key(packet: &ReactorStartPacket) -> (String, String) {
    (
        packet.tenant_id.clone().unwrap_or_default(),
        packet.reactor_name.clone(),
    )
}

/// What the agent keeps of a reactor between two workers.
#[derive(Default)]
pub(crate) struct RunnerState {
    /// The last checkpoint the worker wrote: the next worker starts from it.
    pub checkpoint: Mutex<Option<String>>,
    /// How many times a worker of the reactor said it runs.
    pub starts: AtomicU32,
    /// How many checkpoints the server has stored (CLOACINA-T-1319), and
    /// the number of the last one.
    pub stored: AtomicU32,
    pub stored_number: std::sync::atomic::AtomicU64,
    /// The number of the last checkpoint a worker wrote.
    pub written: std::sync::atomic::AtomicU64,
    /// The injected events no stored checkpoint covers yet
    /// (CLOACINA-T-1320).
    pub unacked: Unacked,
    /// The last report of the worker (CLOACINA-T-1321).
    pub status: Mutex<Option<String>>,
    /// The metrics the workers recorded that are not yet handed to the
    /// delivery socket (CLOACINA-T-1367).
    pub metrics: Mutex<MetricsDelta>,
}

/// Sends a reactor's report to the server on the delivery socket. No answer
/// comes. When the agent cannot send a report, the next report follows.
fn send_status(packet: &ReactorStartPacket, status: &str) {
    let frame = ClientMessage::ReactorStatus {
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        reactor_name: packet.reactor_name.clone(),
        epoch: packet.epoch,
        status: status.to_string(),
    };
    if let (Some(out), Ok(text)) = (socket().as_ref(), serde_json::to_string(&frame)) {
        let _ = out.send(Message::Text(text.into()));
    }
}

/// Reports that the reactor does not run, with the reason and the time of
/// the next try (CLOACINA-T-1736). The rest of the report is that of the
/// last worker, when one reported.
fn report_failure(packet: &ReactorStartPacket, state: &RunnerState, failure: RunnerFailure) {
    let mut held = state.status.lock().expect("status lock");
    let mut report: RunnerReport = held
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    report.failure = Some(failure);
    let Ok(text) = serde_json::to_string(&report) else {
        return;
    };
    send_status(packet, &text);
    *held = Some(text);
}

/// Sends the last report again (CLOACINA-T-1736): between two workers no
/// worker does it, and the server shows an old report as stale.
fn report_again(packet: &ReactorStartPacket, state: &RunnerState) {
    if let Some(text) = state.status.lock().expect("status lock").as_deref() {
        send_status(packet, text);
    }
}

/// The waits between the workers of one reactor: 1 second, then the double
/// after each failure, up to a maximum.
struct RestartWait {
    next: Duration,
    /// How many workers failed in a row.
    failures: u32,
}

impl RestartWait {
    fn new() -> Self {
        RestartWait {
            next: RESTART_BACKOFF,
            failures: 0,
        }
    }

    /// The wait after a worker ended. `ran`: how long it ran the reactor, or
    /// `None` when it did not load it. The time of the load does not count: an
    /// import that runs into its time limit is not a stable run.
    /// `had_packages`: the agent had the files of its packages.
    fn after(&mut self, ran: Option<Duration>, had_packages: bool) -> Duration {
        if ran.is_some_and(|ran| ran >= STABLE_RUN) {
            *self = Self::new();
        }
        self.failures += 1;
        let longest = if had_packages && ran.is_none() {
            LOAD_BACKOFF_MAX
        } else {
            RESTART_BACKOFF_MAX
        };
        let wait = self.next.min(longest);
        self.next = wait * 2;
        wait
    }
}

/// The message of an outcome that is not a success, for the reactor's report.
pub(crate) fn failure_message(outcome: AgentOutcome) -> String {
    match outcome {
        AgentOutcome::Failure { message, .. } | AgentOutcome::Refused { message, .. } => message,
        AgentOutcome::Success { .. } => "the reactor ended".to_string(),
    }
}

/// Sends what a reactor's worker recorded as metrics to the server on the
/// delivery socket (CLOACINA-T-1367). The agent does not keep what it hands
/// to the socket, so it sends nothing twice. With no socket (`out`), the
/// agent keeps the metrics and adds them to what the worker writes next.
fn send_metrics(
    packet: &ReactorStartPacket,
    state: &RunnerState,
    delta: MetricsDelta,
    out: Option<&mpsc::UnboundedSender<Message>>,
) {
    let mut held = state.metrics.lock().expect("metrics lock");
    held.merge(delta, &packet.reactor_name);
    let Ok(metrics) = serde_json::to_string(&*held) else {
        return;
    };
    let frame = ClientMessage::ReactorMetrics {
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        reactor_name: packet.reactor_name.clone(),
        epoch: packet.epoch,
        metrics,
    };
    let Ok(text) = serde_json::to_string(&frame) else {
        return;
    };
    if out.is_some_and(|out| out.send(Message::Text(text.into())).is_ok()) {
        *held = MetricsDelta::default();
    }
}

/// The server's answer to a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckpointAnswer {
    /// The server stored the checkpoint of this number.
    Stored(u64),
    /// This agent is not the owner of the reactor at that epoch.
    Refused,
}

/// One checkpoint on its way to the server.
pub(crate) struct OutgoingCheckpoint {
    /// The agent's number of this checkpoint: 1, 2, 3 for one reactor run,
    /// whichever worker wrote it.
    pub number: u64,
    pub state: String,
    pub firings: Vec<FiringRecord>,
    /// The pushes of the injected events it covers. The agent acks them when
    /// the server stores the checkpoint.
    pub covered: Vec<i64>,
    /// The worker's name for it. The agent gives it back to the worker when
    /// the server stores the checkpoint.
    pub mark: u64,
}

/// How long the agent waits for the answer to a checkpoint before it sends
/// the newest one again.
#[cfg(not(test))]
const RESEND_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(test)]
const RESEND_INTERVAL: Duration = Duration::from_millis(300);

/// The agent's delivery socket, while one is open.
fn socket() -> MutexGuard<'static, Option<mpsc::UnboundedSender<Message>>> {
    static SOCKET: OnceLock<Mutex<Option<mpsc::UnboundedSender<Message>>>> = OnceLock::new();
    SOCKET
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The delivery socket is open for as long as this lives.
pub(crate) struct SocketGuard;

impl SocketGuard {
    pub(crate) fn open(outgoing: mpsc::UnboundedSender<Message>) -> Self {
        *socket() = Some(outgoing);
        SocketGuard
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        *socket() = None;
    }
}

/// Gives the server's answer to the sender of the reactor's checkpoints.
pub(crate) fn checkpoint_answer(reactor_name: &str, epoch: i64, answer: CheckpointAnswer) {
    let running = runners();
    if let Some(runner) = running
        .iter()
        .find(|((_, name), r)| name == reactor_name && r.epoch == epoch)
        .map(|(_, r)| r)
    {
        let _ = runner.answers.send(answer);
    }
}

/// Where a reactor's checkpoints go. Returns whether a socket took the
/// checkpoint.
pub(crate) type CheckpointLink =
    Arc<dyn Fn(&ReactorStartPacket, &OutgoingCheckpoint) -> bool + Send + Sync>;

/// The agent's delivery socket as the link.
pub(crate) fn socket_link() -> CheckpointLink {
    Arc::new(|packet, checkpoint| {
        let frame = ClientMessage::ReactorCheckpoint {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            reactor_name: packet.reactor_name.clone(),
            epoch: packet.epoch,
            version: checkpoint.number,
            state: checkpoint.state.clone(),
            firings: checkpoint
                .firings
                .iter()
                .map(|f| cloacina::delivery::ReactorFiring {
                    reactor: f.reactor.clone(),
                    payload: f.payload.clone(),
                    fired_at_unix_ms: f.fired_at_unix_ms,
                })
                .collect(),
        };
        let Ok(text) = serde_json::to_string(&frame) else {
            return false;
        };
        socket()
            .as_ref()
            .is_some_and(|out| out.send(Message::Text(text.into())).is_ok())
    })
}

/// Sends the checkpoints of one reactor to the server, the newest state each
/// time, with each firing that the server has not stored. The function sends
/// a checkpoint with no answer again. When the server says that this agent is
/// not the owner, the function stops the reactor. Ends when `incoming` closes.
pub(crate) async fn send_checkpoints(
    link: CheckpointLink,
    packet: ReactorStartPacket,
    state: Arc<RunnerState>,
    mut incoming: mpsc::UnboundedReceiver<OutgoingCheckpoint>,
    mut answers: mpsc::UnboundedReceiver<CheckpointAnswer>,
) {
    // The newest checkpoint with no "stored" yet, and what was last sent:
    // its number, and how many firings and covered events went with it.
    let mut pending: Option<OutgoingCheckpoint> = None;
    let mut sent: Option<(u64, usize, usize, u64)> = None;
    let mut resend = tokio::time::interval(RESEND_INTERVAL);
    resend.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut answers_open = true;
    loop {
        let send_now = tokio::select! {
            next = incoming.recv() => match next {
                Some(next) => {
                    // The newest state, and every firing and covered event
                    // still held.
                    let (mut firings, mut covered) = pending
                        .take()
                        .map(|p| (p.firings, p.covered))
                        .unwrap_or_default();
                    firings.extend(next.firings);
                    covered.extend(next.covered);
                    pending = Some(OutgoingCheckpoint { firings, covered, ..next });
                    true
                }
                None => return,
            },
            answer = answers.recv(), if answers_open => match answer {
                Some(CheckpointAnswer::Stored(number)) => {
                    if let Some((sent_number, sent_firings, sent_covered, sent_mark)) = sent
                        && sent_number == number
                    {
                        // CLOACINA-T-1323: the worker tells its stream
                        // sources what this checkpoint covers.
                        tell_stored(packet.tenant_id.as_deref(), &packet.reactor_name, sent_mark);
                        state.stored.fetch_add(1, Ordering::SeqCst);
                        state.stored_number.store(number, Ordering::SeqCst);
                        sent = None;
                        // The firings and the covered events that went with
                        // the one now stored are the first of those held.
                        let acked: Vec<i64> = match pending.as_mut() {
                            Some(p) => {
                                p.firings.drain(..sent_firings.min(p.firings.len()));
                                p.covered
                                    .drain(..sent_covered.min(p.covered.len()))
                                    .collect()
                            }
                            None => Vec::new(),
                        };
                        if pending.as_ref().is_some_and(|p| p.number == number) {
                            pending = None;
                        }
                        // CLOACINA-T-1320: a stored checkpoint covers these
                        // events: they are acked and no longer kept.
                        if !acked.is_empty() {
                            state
                                .unacked
                                .lock()
                                .expect("unacked lock")
                                .retain(|(id, _)| !acked.contains(id));
                            for id in acked {
                                ack_event(id);
                            }
                        }
                    }
                    pending.is_some() && sent.is_none()
                }
                Some(CheckpointAnswer::Refused) => {
                    warn!(
                        reactor = %packet.reactor_name,
                        epoch = packet.epoch,
                        "the server refused the checkpoint: this agent is not the owner; \
                         the reactor is stopped here"
                    );
                    worker::dispatch_registry().cancel(&packet.stop_id());
                    return;
                }
                None => {
                    answers_open = false;
                    false
                }
            },
            // No answer in time: the socket closed, or the server could not
            // store it.
            _ = resend.tick() => pending.is_some(),
        };
        if send_now
            && let Some(checkpoint) = pending.as_ref()
            && link(&packet, checkpoint)
        {
            sent = Some((
                checkpoint.number,
                checkpoint.firings.len(),
                checkpoint.covered.len(),
                checkpoint.mark,
            ));
            resend.reset();
        }
    }
}

/// Where the runner gets the files of the packet's packages.
pub(crate) enum PackageSource {
    Server {
        http: reqwest::Client,
        server: String,
        api_key: ApiKey,
        cache_dir: Arc<PathBuf>,
    },
    #[cfg(test)]
    Given(Vec<PreparedPackage>),
}

impl PackageSource {
    async fn packages(&self, packet: &ReactorStartPacket) -> Result<Vec<PreparedPackage>, String> {
        match self {
            PackageSource::Server {
                http,
                server,
                api_key,
                cache_dir,
            } => {
                let mut packages = Vec::with_capacity(packet.packages.len());
                for part in &packet.packages {
                    let package = prepare_package(
                        &part.artifact,
                        part.language.as_deref(),
                        http,
                        server,
                        api_key,
                        cache_dir.as_path(),
                    )
                    .await
                    .map_err(|outcome| {
                        format!(
                            "package '{}': {}",
                            part.package_name,
                            failure_message(outcome)
                        )
                    })?;
                    packages.push(package);
                }
                Ok(packages)
            }
            #[cfg(test)]
            PackageSource::Given(packages) => Ok(packages.clone()),
        }
    }
}

/// Runs a reactor until a stop comes. Starts its worker, and starts a new
/// one from the last checkpoint when it exits. `cancel` is the stop.
// Cognitive complexity 26 (limit 25), 12 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn run_reactor(
    packet: &ReactorStartPacket,
    source: &PackageSource,
    link: Option<(CheckpointLink, mpsc::UnboundedReceiver<CheckpointAnswer>)>,
    settings: &worker::WorkerSettings,
    state: &Arc<RunnerState>,
    mut control: mpsc::UnboundedReceiver<String>,
    mut cancel: tokio::sync::oneshot::Receiver<()>,
) {
    let linked = link.is_some();
    // The first worker starts from what the server had stored when it sent
    // the start, from this owner or the one before. A later worker starts
    // from the last checkpoint this agent holds, which is that or newer.
    {
        let mut held = state.checkpoint.lock().expect("checkpoint lock");
        if held.is_none() {
            *held = packet.checkpoint.clone();
        }
    }
    // The worker's job has the checkpoint once, not also in its packet.
    let mut job_packet = packet.clone();
    job_packet.checkpoint = None;
    // The checkpoints go to the server on a task of their own, so a slow
    // server does not hold the worker's events.
    let outgoing = link.map(|(link, answers)| {
        let (tx, rx) = mpsc::unbounded_channel::<OutgoingCheckpoint>();
        tokio::spawn(send_checkpoints(
            link,
            job_packet.clone(),
            state.clone(),
            rx,
            answers,
        ));
        tx
    });
    let mut restart = RestartWait::new();
    loop {
        // When the worker said that the reactor runs.
        let mut runs_since: Option<Instant> = None;
        let packages = source.packages(packet).await;
        // CLOACINA-T-1320: the events a worker before this one had and that
        // no stored checkpoint covers go to this worker first. The lines
        // still in the channel are those same events.
        let replay: Vec<String> = {
            let unacked = state.unacked.lock().expect("unacked lock");
            while control.try_recv().is_ok() {}
            unacked.iter().map(|(_, line)| line.clone()).collect()
        };
        let had_packages = packages.is_ok();
        let end = match packages {
            Ok(packages) => {
                let job = ReactorJob {
                    packet: job_packet.clone(),
                    packages,
                    work_dir: PathBuf::new(),
                    log_format: settings.log_format.to_string(),
                    max_unpacked_bytes: settings.max_unpacked_bytes,
                    checkpoint: state.checkpoint.lock().expect("checkpoint lock").clone(),
                    #[cfg(test)]
                    test_graph: matches!(source, PackageSource::Given(_)),
                };
                let mut on_event = |event: RunnerEvent| match event {
                    RunnerEvent::Started => {
                        state.starts.fetch_add(1, Ordering::SeqCst);
                        runs_since = Some(Instant::now());
                        info!(reactor = %packet.reactor_name, epoch = packet.epoch, "the reactor's worker runs");
                    }
                    RunnerEvent::Status(report) => {
                        send_status(packet, &report);
                        *state.status.lock().expect("status lock") = Some(report);
                    }
                    RunnerEvent::Metrics(delta) => {
                        // A runner with no link to the server keeps what
                        // its worker recorded.
                        let socket = linked.then(socket);
                        send_metrics(
                            packet,
                            state,
                            delta,
                            socket.as_ref().and_then(|out| out.as_ref()),
                        )
                    }
                    RunnerEvent::Checkpoint {
                        state: text,
                        firings,
                        covered,
                        mark,
                        ..
                    } => {
                        *state.checkpoint.lock().expect("checkpoint lock") = Some(text.clone());
                        let number = state.written.fetch_add(1, Ordering::SeqCst) + 1;
                        if let Some(outgoing) = &outgoing {
                            let _ = outgoing.send(OutgoingCheckpoint {
                                number,
                                state: text,
                                firings,
                                covered,
                                mark,
                            });
                        }
                    }
                };
                #[cfg(unix)]
                {
                    worker::run_reactor_worker(
                        job,
                        settings,
                        &mut cancel,
                        &mut control,
                        replay,
                        &mut on_event,
                    )
                    .await
                }
                #[cfg(not(unix))]
                {
                    let _ = (job, &mut control, replay, &mut on_event);
                    RunnerEnd::Exited("a reactor's worker needs a Unix system".to_string())
                }
            }
            Err(e) => RunnerEnd::Exited(e),
        };
        match end {
            RunnerEnd::Stopped => {
                info!(reactor = %packet.reactor_name, epoch = packet.epoch, "the reactor is stopped");
                return;
            }
            RunnerEnd::Exited(why) => {
                let wait = restart.after(runs_since.map(|at| at.elapsed()), had_packages);
                warn!(
                    reactor = %packet.reactor_name,
                    epoch = packet.epoch,
                    again_in_s = wait.as_secs(),
                    "the reactor's worker ended: {why}"
                );
                report_failure(
                    packet,
                    state,
                    RunnerFailure::new(&why, restart.failures, wait),
                );
                let next_try = tokio::time::sleep(wait);
                tokio::pin!(next_try);
                loop {
                    tokio::select! {
                        () = &mut next_try => break,
                        () = tokio::time::sleep(STATUS_REFRESH) => report_again(packet, state),
                        _ = &mut cancel => return,
                    }
                }
            }
        }
    }
}

/// Takes a start: runs the reactor on this agent until a stop comes. The
/// reactor holds one slot. The agent acks and ignores a start whose epoch is
/// not above the epoch it runs for the reactor. A higher epoch stops the
/// older worker.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_reactor_runner(
    http: reqwest::Client,
    server: String,
    api_key: ApiKey,
    packet: ReactorStartPacket,
    in_flight: Arc<AtomicU32>,
    ack_tx: mpsc::UnboundedSender<Message>,
    push_id: i64,
    cache_dir: Arc<PathBuf>,
    settings: Arc<worker::WorkerSettings>,
) {
    let key = runner_key(&packet);
    let stop_id = packet.stop_id();
    let (control_tx, control_rx) = mpsc::unbounded_channel::<String>();
    let (answers_tx, answers_rx) = mpsc::unbounded_channel::<CheckpointAnswer>();
    let unacked: Unacked = Default::default();
    let cancel = {
        let mut running = runners();
        if let Some(old) = running.get(&key) {
            if old.epoch >= packet.epoch {
                debug!(
                    reactor = %packet.reactor_name,
                    epoch = packet.epoch,
                    runs = old.epoch,
                    "a start of an epoch this agent runs or has passed: ignored"
                );
                drop(running);
                finish_and_ack(&ack_tx, push_id);
                return;
            }
            worker::dispatch_registry().cancel(&old.stop_id);
        }
        // A stop that came before its start: the reactor is not started.
        let Some(cancel) = worker::dispatch_registry().begin(&stop_id) else {
            drop(running);
            finish_and_ack(&ack_tx, push_id);
            return;
        };
        // The events that came before this start go to the reactor first.
        if let Some(early) = early_events().remove(&key) {
            let mut kept = unacked.lock().expect("unacked lock");
            for (id, line) in early {
                kept.push_back((id, line.clone()));
                let _ = control_tx.send(line);
            }
        }
        running.insert(
            key.clone(),
            Running {
                epoch: packet.epoch,
                stop_id: stop_id.clone(),
                control: control_tx,
                answers: answers_tx,
                unacked: unacked.clone(),
            },
        );
        cancel
    };
    in_flight.fetch_add(1, Ordering::SeqCst);
    tokio::spawn(async move {
        let source = PackageSource::Server {
            http,
            server,
            api_key,
            cache_dir,
        };
        let state = Arc::new(RunnerState {
            unacked: unacked.clone(),
            ..Default::default()
        });
        run_reactor(
            &packet,
            &source,
            Some((socket_link(), answers_rx)),
            &settings,
            &state,
            control_rx,
            cancel,
        )
        .await;
        worker::dispatch_registry().end(&stop_id);
        {
            let mut running = runners();
            if running.get(&key).is_some_and(|r| r.epoch == packet.epoch) {
                running.remove(&key);
            }
        }
        // The events no stored checkpoint covers are not acked: the server
        // sends them to the reactor's next owner.
        for (id, _) in unacked.lock().expect("unacked lock").drain(..) {
            push_registry().abandon(id);
        }
        if crate::drain::draining() {
            // The agent stops: the start stays open, and the server gives
            // the reactor to another agent when this one is gone.
            push_registry().abandon(push_id);
        } else {
            finish_and_ack(&ack_tx, push_id);
        }
        in_flight.fetch_sub(1, Ordering::SeqCst);
    });
}

#[cfg(test)]
pub(crate) mod tests;
