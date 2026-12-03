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
//! process for the reactor, which holds its accumulators, the reactor and the
//! graphs bound to it for as long as the reactor runs here: the event-fed
//! graph runner. The reactor holds one slot of the agent for that time, and
//! the push of its start stays in work, so the heartbeat renews the lease of
//! the start's outbox row.
//!
//! **In the worker** ([`run_reactor_job`]): the packages are loaded as a
//! daemon loads them, into a scheduler whose state store is in memory. After
//! a write of the state the worker writes all of it on its result pipe as
//! one checkpoint, at most every [`CHECKPOINT_INTERVAL`] in a burst. Lines
//! that follow the job on stdin are [`ReactorControl`] lines.
//!
//! **In the agent** ([`spawn_reactor_runner`]): the worker has no time limit
//! and no CPU limit; the memory watchdog holds it to the packet's request,
//! else the default share. A worker that exits is started again from the
//! last checkpoint, after a backoff. A stop (a cancel packet of the start's
//! [`ReactorStartPacket::stop_id`]) ends the worker, acks the start and
//! frees the slot.
//!
//! **Checkpoints** (CLOACINA-T-1319): the start carries the last checkpoint
//! the server has stored, and the first worker starts from it. The agent
//! sends each checkpoint of the worker on its delivery socket, with the
//! firings since the one before, and the server answers on the same socket.
//! It stores a checkpoint only of the owner at the current epoch. An agent
//! that is told it is not the owner stops the reactor. A checkpoint with no
//! answer (the socket closed, or the server could not store it) is sent
//! again, the newest state each time.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use cloacina::computation_graph::packaging_bridge;
use cloacina::computation_graph::registry::{EndpointRegistry, EndpointScope};
use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::computation_graph::state_store::{FiringRecord, MemoryStateStore, StateSnapshot};
use cloacina::delivery::{ClientMessage, DELIVERY_PROTOCOL_VERSION};
use cloacina::fleet::{AgentOutcome, FailureClassification, ReactorStartPacket};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::worker::{self, PreparedPackage, Providers, WorkerEvent};

/// The least time between two checkpoints of one reactor.
pub(crate) const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(500);

/// The first wait before a reactor's worker is started again, and the most.
const RESTART_BACKOFF: Duration = Duration::from_secs(1);
const RESTART_BACKOFF_MAX: Duration = Duration::from_secs(30);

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
    /// An event for an accumulator of the reactor. `data` is base64.
    Event { accumulator: String, data: String },
}

/// What a reactor's worker says to its agent.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RunnerEvent {
    /// The packages are loaded and the reactor runs.
    Started,
    /// All the state of the reactor and its accumulators, and the firings
    /// since the checkpoint before.
    Checkpoint {
        version: u64,
        state: String,
        firings: Vec<FiringRecord>,
    },
}

/// How a reactor's worker ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunnerEnd {
    /// The agent stopped it: a stop of the server, or the agent's drain.
    Stopped,
    /// It exited, was killed over its memory limit, or could not load.
    Exited(String),
}

// ────────────────────────────────────────────────────────────────────
// In the worker
// ────────────────────────────────────────────────────────────────────

fn load_failure(message: String) -> AgentOutcome {
    AgentOutcome::Failure {
        message,
        classification: FailureClassification::Validation,
    }
}

/// Load the reactor of the job and run it. Returns only when the reactor
/// cannot be loaded; else the agent ends this process.
pub(crate) async fn run_reactor_job(
    job: ReactorJob,
    write_event: &dyn Fn(&WorkerEvent),
    control: std::sync::mpsc::Receiver<String>,
) -> AgentOutcome {
    let packet = &job.packet;
    let tenant = packet.tenant_id.clone();
    let store = match job.checkpoint.as_deref() {
        Some(text) => {
            let snapshot = BASE64
                .decode(text)
                .map_err(|e| format!("the checkpoint is not base64: {e}"))
                .and_then(|bytes| StateSnapshot::from_bytes(&bytes));
            match snapshot {
                Ok(snapshot) => MemoryStateStore::restored(snapshot),
                Err(e) => return load_failure(e),
            }
        }
        None => MemoryStateStore::new(),
    };
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone())
        .with_state_store(store.clone().into(), tenant.as_deref());

    if packet.packages.len() != job.packages.len() {
        return load_failure("the reactor job does not have the files of each package".into());
    }
    for (part, package) in packet.packages.iter().zip(&job.packages) {
        if let Err(e) = load_part(&job, part, package, &scheduler).await {
            return load_failure(format!(
                "reactor '{}': package '{}': {e}",
                packet.reactor_name, part.package_name
            ));
        }
    }
    info!(
        reactor = %packet.reactor_name,
        epoch = packet.epoch,
        restored = job.checkpoint.is_some(),
        "the reactor runs"
    );
    write_event(&WorkerEvent::Started);

    // The control lines, read on a thread and applied in order.
    let (control_tx, mut control_rx) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        while let Ok(line) = control.recv() {
            if control_tx.send(line).is_err() {
                break;
            }
        }
    });
    let control_registry = registry.clone();
    let control_tenant = tenant.clone();
    tokio::spawn(async move {
        while let Some(line) = control_rx.recv().await {
            apply_control(&control_registry, control_tenant.as_deref(), &line).await;
        }
    });

    // The checkpoints: after a write, all the state at once, and no sooner
    // than the interval after the one before.
    let mut sent_version = store.version();
    let mut last_sent: Option<Instant> = None;
    loop {
        if store.version() == sent_version {
            store.changed().await;
        }
        if let Some(at) = last_sent {
            let since = at.elapsed();
            if since < CHECKPOINT_INTERVAL {
                tokio::time::sleep(CHECKPOINT_INTERVAL - since).await;
            }
        }
        let (version, snapshot) = store.snapshot();
        if version == sent_version {
            continue;
        }
        match snapshot.to_bytes() {
            Ok(bytes) => write_event(&WorkerEvent::Checkpoint {
                version,
                state: BASE64.encode(bytes),
                firings: store.take_firings(),
            }),
            Err(e) => warn!(reactor = %packet.reactor_name, "{e}"),
        }
        sent_version = version;
        last_sent = Some(Instant::now());
    }
}

/// Load what one package gives to the reactor: the reactor's declaration and
/// the graph bound to it.
async fn load_part(
    job: &ReactorJob,
    part: &cloacina::fleet::ReactorPackagePart,
    package: &PreparedPackage,
    scheduler: &ComputationGraphScheduler,
) -> Result<(), String> {
    let packet = &job.packet;
    let tenant = packet.tenant_id.clone();
    if part.language.as_deref() == Some("python") {
        return Err("a Python graph does not run in the graph runner yet (CLOACINA-T-1322)".into());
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
    if let Some(reactor) = &part.reactor {
        packaging_bridge::dispatch_package_reactors_into_scheduler_in(
            std::slice::from_ref(reactor),
            scheduler,
            &part.accumulator_overrides,
            tenant.clone(),
            providers,
            graph_reactor,
        )
        .await?;
    }
    if let Some(graph) = &part.graph {
        #[cfg(test)]
        let test_graph = job.test_graph;
        #[cfg(not(test))]
        let test_graph = false;
        let mut declaration = if test_graph {
            #[cfg(test)]
            {
                tests::test_declaration(graph)
            }
            #[cfg(not(test))]
            {
                unreachable!()
            }
        } else {
            let library = package
                .library
                .as_ref()
                .ok_or("the package has no library")?;
            let bytes = tokio::fs::read(library)
                .await
                .map_err(|e| format!("read the library {library:?}: {e}"))?;
            packaging_bridge::try_build_declaration_from_ffi_in(graph, &bytes, providers)?
        };
        declaration.tenant_id = tenant;
        scheduler.load_graph_in(declaration, providers).await?;
    }
    Ok(())
}

async fn apply_control(registry: &EndpointRegistry, tenant: Option<&str>, line: &str) {
    match serde_json::from_str::<ReactorControl>(line) {
        Ok(ReactorControl::Event { accumulator, data }) => match BASE64.decode(&data) {
            Ok(bytes) => {
                if let Err(e) = registry
                    .send_to_accumulator(&accumulator, EndpointScope::of(tenant), bytes)
                    .await
                {
                    warn!(accumulator = %accumulator, "the event was not taken: {e}");
                }
            }
            Err(e) => warn!(accumulator = %accumulator, "the event is not base64: {e}"),
        },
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

/// Send a control line to the worker of a reactor this agent runs. Returns
/// whether the reactor runs here.
#[allow(dead_code)] // The inject route of CLOACINA-T-1320 calls it.
pub(crate) fn send_control(tenant: Option<&str>, reactor: &str, control: &ReactorControl) -> bool {
    let key = (tenant.unwrap_or_default().to_string(), reactor.to_string());
    let Ok(line) = serde_json::to_string(control) else {
        return false;
    };
    runners()
        .get(&key)
        .is_some_and(|running| running.control.send(line).is_ok())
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
}

/// The server's answer to a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckpointAnswer {
    /// The checkpoint of this number is stored.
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
}

/// How long the agent waits for the answer to a checkpoint before it sends
/// the newest one again.
#[cfg(not(test))]
const RESEND_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(test)]
const RESEND_INTERVAL: Duration = Duration::from_millis(300);

/// The agent's delivery socket, while one is open.
fn socket() -> MutexGuard<'static, Option<mpsc::UnboundedSender<crate::Message>>> {
    static SOCKET: OnceLock<Mutex<Option<mpsc::UnboundedSender<crate::Message>>>> = OnceLock::new();
    SOCKET
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The delivery socket is open for as long as this lives.
pub(crate) struct SocketGuard;

impl SocketGuard {
    pub(crate) fn open(outgoing: mpsc::UnboundedSender<crate::Message>) -> Self {
        *socket() = Some(outgoing);
        SocketGuard
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        *socket() = None;
    }
}

/// Give the server's answer to the sender of the reactor's checkpoints.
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

/// Where a reactor's checkpoints go. Returns whether the checkpoint was
/// handed to a socket.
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
            .is_some_and(|out| out.send(crate::Message::Text(text.into())).is_ok())
    })
}

/// Send the checkpoints of one reactor to the server, the newest state each
/// time, with every firing not yet stored. A checkpoint with no answer is
/// sent again. When the server says this agent is not the owner, the reactor
/// is stopped. Ends when `incoming` closes.
pub(crate) async fn send_checkpoints(
    link: CheckpointLink,
    packet: ReactorStartPacket,
    state: Arc<RunnerState>,
    mut incoming: mpsc::UnboundedReceiver<OutgoingCheckpoint>,
    mut answers: mpsc::UnboundedReceiver<CheckpointAnswer>,
) {
    // The newest checkpoint with no "stored" yet, and what was last sent:
    // its number and how many firings went with it.
    let mut pending: Option<OutgoingCheckpoint> = None;
    let mut sent: Option<(u64, usize)> = None;
    let mut resend = tokio::time::interval(RESEND_INTERVAL);
    resend.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut answers_open = true;
    loop {
        let send_now = tokio::select! {
            next = incoming.recv() => match next {
                Some(next) => {
                    // The newest state, and every firing still held.
                    let mut firings = pending.take().map(|p| p.firings).unwrap_or_default();
                    firings.extend(next.firings);
                    pending = Some(OutgoingCheckpoint { firings, ..next });
                    true
                }
                None => return,
            },
            answer = answers.recv(), if answers_open => match answer {
                Some(CheckpointAnswer::Stored(number)) => {
                    if let Some((sent_number, sent_firings)) = sent
                        && sent_number == number
                    {
                        state.stored.fetch_add(1, Ordering::SeqCst);
                        state.stored_number.store(number, Ordering::SeqCst);
                        sent = None;
                        match pending.as_mut() {
                            Some(p) if p.number == number => pending = None,
                            // A newer one came since: its first firings
                            // went with the one now stored.
                            Some(p) => {
                                p.firings.drain(..sent_firings.min(p.firings.len()));
                            }
                            None => {}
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
            sent = Some((checkpoint.number, checkpoint.firings.len()));
            resend.reset();
        }
    }
}

/// Where the runner gets the files of the packet's packages.
pub(crate) enum PackageSource {
    Server {
        http: reqwest::Client,
        server: String,
        api_key: String,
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
                    let package = crate::prepare_package(
                        &part.artifact,
                        part.language.as_deref(),
                        http,
                        server,
                        api_key,
                        cache_dir.as_path(),
                    )
                    .await
                    .map_err(|outcome| format!("package '{}': {outcome:?}", part.package_name))?;
                    packages.push(package);
                }
                Ok(packages)
            }
            #[cfg(test)]
            PackageSource::Given(packages) => Ok(packages.clone()),
        }
    }
}

/// Run a reactor until it is stopped: start its worker, and start it again
/// from the last checkpoint when it exits. `cancel` is the stop.
pub(crate) async fn run_reactor(
    packet: &ReactorStartPacket,
    source: &PackageSource,
    link: Option<(CheckpointLink, mpsc::UnboundedReceiver<CheckpointAnswer>)>,
    settings: &worker::WorkerSettings,
    state: &Arc<RunnerState>,
    mut control: mpsc::UnboundedReceiver<String>,
    mut cancel: tokio::sync::oneshot::Receiver<()>,
) {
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
    let mut backoff = RESTART_BACKOFF;
    loop {
        let began = Instant::now();
        let packages = source.packages(packet).await;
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
                        info!(reactor = %packet.reactor_name, epoch = packet.epoch, "the reactor's worker runs");
                    }
                    RunnerEvent::Checkpoint {
                        state: text,
                        firings,
                        ..
                    } => {
                        *state.checkpoint.lock().expect("checkpoint lock") = Some(text.clone());
                        let number = state.written.fetch_add(1, Ordering::SeqCst) + 1;
                        if let Some(outgoing) = &outgoing {
                            let _ = outgoing.send(OutgoingCheckpoint {
                                number,
                                state: text,
                                firings,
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
                        &mut on_event,
                    )
                    .await
                }
                #[cfg(not(unix))]
                {
                    let _ = (job, &mut control, &mut on_event);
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
                if began.elapsed() >= STABLE_RUN {
                    backoff = RESTART_BACKOFF;
                }
                warn!(
                    reactor = %packet.reactor_name,
                    epoch = packet.epoch,
                    again_in_s = backoff.as_secs(),
                    "the reactor's worker ended: {why}"
                );
                tokio::select! {
                    () = tokio::time::sleep(backoff) => {}
                    _ = &mut cancel => return,
                }
                backoff = (backoff * 2).min(RESTART_BACKOFF_MAX);
            }
        }
    }
}

/// Take a start: run the reactor on this agent until it is stopped. The
/// reactor holds one slot. A start whose epoch is not above the one this
/// agent runs for the reactor is acked and ignored; a higher one stops the
/// older worker.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_reactor_runner(
    http: reqwest::Client,
    server: String,
    api_key: String,
    packet: ReactorStartPacket,
    in_flight: Arc<AtomicU32>,
    ack_tx: mpsc::UnboundedSender<crate::Message>,
    push_id: i64,
    cache_dir: Arc<PathBuf>,
    settings: Arc<worker::WorkerSettings>,
) {
    let key = runner_key(&packet);
    let stop_id = packet.stop_id();
    let (control_tx, control_rx) = mpsc::unbounded_channel::<String>();
    let (answers_tx, answers_rx) = mpsc::unbounded_channel::<CheckpointAnswer>();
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
                crate::finish_and_ack(&ack_tx, push_id);
                return;
            }
            worker::dispatch_registry().cancel(&old.stop_id);
        }
        // A stop that came before its start: the reactor is not started.
        let Some(cancel) = worker::dispatch_registry().begin(&stop_id) else {
            drop(running);
            crate::finish_and_ack(&ack_tx, push_id);
            return;
        };
        running.insert(
            key.clone(),
            Running {
                epoch: packet.epoch,
                stop_id: stop_id.clone(),
                control: control_tx,
                answers: answers_tx,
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
        let state = Arc::new(RunnerState::default());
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
        if crate::drain::draining() {
            // The agent stops: the start stays open, and the server gives
            // the reactor to another agent when this one is gone.
            crate::push_registry().abandon(push_id);
        } else {
            crate::finish_and_ack(&ack_tx, push_id);
        }
        in_flight.fetch_sub(1, Ordering::SeqCst);
    });
}

#[cfg(test)]
pub(crate) mod tests;
