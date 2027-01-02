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

//! The accumulator trait, its runtimes, and the types they use.
//!
//! An accumulator is the input adapter of a reactor. It is a long-lived task
//! that takes events from a source, can combine them, and pushes typed
//! boundaries to the reactor. CLOACINA-D-0004 is the full specification.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, oneshot, watch};

use crate::computation_graph::types::{self, SourceName};
use crate::reactor::runtime::PersistBarriers;

pub mod stream_backend;

// =============================================================================
// Accumulator Health
// =============================================================================

/// The health state of an accumulator, which it reports on a watch channel.
///
/// The reactor watches these states. It waits for them at its start
/// (Warming → Live), and detects a degraded state (Live → Degraded).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccumulatorHealth {
    /// The accumulator started, and can load its checkpoint.
    Starting,
    /// The accumulator loaded its checkpoint, and connects to its source.
    /// The socket already works.
    Connecting,
    /// The accumulator has its connection, processes events and pushes
    /// boundaries.
    Live,
    /// The accumulator was live and lost its source connection. The socket
    /// still works, and the accumulator tries again.
    Disconnected,
    /// A passthrough accumulator, with no source to connect to. It is always
    /// healthy.
    SocketOnly,
}

impl std::fmt::Display for AccumulatorHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Starting => write!(f, "starting"),
            Self::Connecting => write!(f, "connecting"),
            Self::Live => write!(f, "live"),
            Self::Disconnected => write!(f, "disconnected"),
            Self::SocketOnly => write!(f, "socket_only"),
        }
    }
}

impl AccumulatorHealth {
    /// Maps the `AccumulatorHealth` state onto the label values of the
    /// `cloacina_component_health` gauge (`starting | healthy | degraded`).
    /// Operators want a small set of words for all components. The details of
    /// each component are on the `/v1/health` endpoints.
    pub fn as_state_label(&self) -> &'static str {
        match self {
            Self::Starting | Self::Connecting => "starting",
            Self::Live | Self::SocketOnly => "healthy",
            Self::Disconnected => "degraded",
        }
    }
}

/// Makes the channel on which an accumulator reports its health.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn health_channel() -> (
    watch::Sender<AccumulatorHealth>,
    watch::Receiver<AccumulatorHealth>,
) {
    watch::channel(AccumulatorHealth::Starting)
}

/// An error of an accumulator.
#[derive(Debug, thiserror::Error)]
pub enum AccumulatorError {
    /// The start of the accumulator failed. The value is the error text.
    #[error("accumulator init failed: {0}")]
    Init(String),
    /// The run of the accumulator failed. The value is the error text.
    #[error("accumulator run failed: {0}")]
    Run(String),
    /// The send of a boundary failed. The value is the error text.
    #[error("send failed: {0}")]
    Send(String),
    /// A checkpoint save or load failed. The value is the error text.
    #[error("checkpoint error: {0}")]
    Checkpoint(String),
    /// CLOACINA-T-1327: the boundary is over the value limit, and the sender
    /// did not send it.
    #[error(
        "the value of {bytes} bytes is over the limit of {limit} bytes. Pass large data as a \
         pointer, or raise {}",
        crate::reactor::limits::VALUE_SETTING
    )]
    ValueTooLarge {
        /// The size of the value, in bytes.
        bytes: usize,
        /// The value limit, in bytes.
        limit: u64,
    },
}

/// An accumulator takes events from a source and pushes boundaries to a
/// reactor.
///
/// It has two input paths:
/// - Event source (optional): an [`EventSource`] pulls events from a source.
/// - Socket receiver: callers push events in from outside. It always works.
///
/// Both paths go through `process()`, which the runtime calls one event at a
/// time.
///
/// To add an active event loop, implement [`EventSource`] and give it to
/// [`accumulator_runtime_with_source`]. The processor owns `&mut self` for
/// `process()`, and the event source runs on its own task.
#[async_trait::async_trait]
pub trait Accumulator: Send + 'static {
    /// The typed boundary that the accumulator makes for the reactor.
    type Output: Serialize + Send + 'static;

    /// Processes raw event bytes, and can make a boundary. The implementor
    /// owns the deserialization: the runtime does not know the format. The
    /// processor task calls it one event at a time, so `&mut self` has no
    /// other user at the same time.
    ///
    /// The trait has no default body on purpose. A default with
    /// `where Self::Output: DeserializeOwned` does not work for the generic
    /// runtime (`accumulator_runtime<A: Accumulator>`). That runtime calls
    /// `process` for *any* `A` whose `Output` has only the `Serialize` bound. A
    /// tighter bound breaks the rule that the runtime does not know the format.
    /// For a passthrough accumulator with no extra code, use the
    /// `#[passthrough_accumulator]` macro, which generates this method.
    fn process(&mut self, event: Vec<u8>) -> Option<Self::Output>;

    /// The runtime calls it at start, before the first event. Use it to
    /// restore state from the last checkpoint.
    async fn init(&mut self, _ctx: &AccumulatorContext) -> Result<(), AccumulatorError> {
        Ok(())
    }

    /// The runtime calls it after each processed event (CLOACINA-T-1228). Use
    /// it to save the state of the accumulator, for example with
    /// `ctx.checkpoint`, so that `init` can load it after a restart. The
    /// default saves nothing.
    async fn save_state(&mut self, _ctx: &AccumulatorContext) -> Result<(), AccumulatorError> {
        Ok(())
    }
}

/// An event source pulls events from an external source, and pushes them into
/// the merge channel of the accumulator. It runs on its own tokio task, apart
/// from the processor that calls [`Accumulator::process()`].
///
/// This is the correct way to add an active event loop to an accumulator.
/// The event source takes ownership (`self`, not `&mut self`). So it runs at
/// the same time as the processor, with no borrow conflict.
///
/// For a source on a stream broker, see also
/// [`StreamBackend`](crate::accumulator::stream_backend::StreamBackend).
#[async_trait::async_trait]
pub trait EventSource: Send + 'static {
    /// Runs the event loop. Push raw event bytes into `events` until the
    /// shutdown signal comes or the source has no more events. When this
    /// returns, the processor continues with the socket events until
    /// shutdown.
    async fn run(
        self,
        events: mpsc::Sender<Vec<u8>>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<(), AccumulatorError>;

    /// What tells the source how many of its events the host has stored
    /// (CLOACINA-T-1323). The runtime reads it before [`run`](Self::run).
    /// With `None`, the runtime tells the source nothing.
    fn ack(&self) -> Option<Arc<dyn SourceAck>> {
        None
    }
}

/// Tells a stream source how far the host has stored its events
/// (CLOACINA-T-1323). A source that reads from a broker commits its position
/// from this. So after a restart, it reads again each event that the host did
/// not store.
pub trait SourceAck: Send + Sync {
    /// The host stored the first `count` events that the source pushed. With
    /// no store, the host took them, and a stop of the process loses them. It
    /// must be fast and must not block, because the runtime calls it on the
    /// path of each event.
    fn durable(&self, count: u64);
}

/// The handle that stores the state of an accumulator in a [`StateStore`]:
/// the database, or the memory store of a graph runner (CLOACINA-T-1318).
///
/// It holds one checkpoint value for each (graph_name, accumulator_name).
/// The values use the bincode wire format.
///
/// [`StateStore`]: crate::reactor::state_store::StateStore
#[derive(Clone)]
pub struct CheckpointHandle {
    store: crate::reactor::state_store::StateHandle,
    graph_name: String,
    accumulator_name: String,
}

impl CheckpointHandle {
    /// Makes a checkpoint handle for the graph and the accumulator. `store` is
    /// a DAL or a [`StateHandle`](crate::reactor::state_store::StateHandle).
    pub fn new(
        store: impl Into<crate::reactor::state_store::StateHandle>,
        graph_name: String,
        accumulator_name: String,
    ) -> Self {
        Self {
            store: store.into(),
            graph_name,
            accumulator_name,
        }
    }

    /// Stores the state of the accumulator.
    ///
    /// # Errors
    /// Returns `Checkpoint` when `state` does not serialize, or the store cannot save it.
    pub async fn save<T: Serialize>(&self, state: &T) -> Result<(), AccumulatorError> {
        let bytes = types::serialize(state)
            .map_err(|e| AccumulatorError::Checkpoint(format!("serialization failed: {}", e)))?;
        let result = self
            .store
            .save_checkpoint(&self.graph_name, &self.accumulator_name, bytes)
            .await
            .map_err(AccumulatorError::Checkpoint);
        // Only count successful writes — failed checkpoints surface via
        // `cloacina_accumulator_events_total` already (the event still
        // emitted) plus the warning log emitted by the caller.
        if result.is_ok() {
            metrics::counter!(
                "cloacina_accumulator_checkpoint_writes_total",
                "graph" => self.graph_name.clone(),
                "accumulator" => self.accumulator_name.clone(),
            )
            .increment(1);
        }
        result
    }

    /// Loads the stored state of the accumulator.
    ///
    /// # Errors
    /// Returns `Checkpoint` when the store cannot load the state, or the stored bytes do not
    /// deserialize.
    pub async fn load<T: DeserializeOwned>(&self) -> Result<Option<T>, AccumulatorError> {
        let bytes = self
            .store
            .load_checkpoint(&self.graph_name, &self.accumulator_name)
            .await
            .map_err(AccumulatorError::Checkpoint)?;
        match bytes {
            Some(data) => {
                let state = types::deserialize(&data).map_err(|e| {
                    AccumulatorError::Checkpoint(format!("deserialization failed: {}", e))
                })?;
                Ok(Some(state))
            }
            None => Ok(None),
        }
    }

    /// The store, for other checkpoint operations.
    pub fn store(&self) -> &crate::reactor::state_store::StateHandle {
        &self.store
    }

    /// The graph name of this handle.
    pub fn graph_name(&self) -> &str {
        &self.graph_name
    }

    /// The accumulator name of this handle.
    pub fn accumulator_name(&self) -> &str {
        &self.accumulator_name
    }
}

/// The context that the runtime gives to the accumulator.
pub struct AccumulatorContext {
    /// Sends a boundary to the reactor.
    pub output: BoundarySender,
    /// The name of the accumulator, for the registry and the logs.
    pub name: String,
    /// The shutdown signal. The accumulator must stop when it comes.
    pub shutdown: watch::Receiver<bool>,
    /// The handle that stores the state of the accumulator. `None` when no
    /// store is available (for example, embedded use with no database).
    pub checkpoint: Option<CheckpointHandle>,
    /// The sender of the health state. `None` when nothing reads the health
    /// (for example, tests or embedded use).
    pub health: Option<watch::Sender<AccumulatorHealth>>,
}

/// Sends serialized boundaries to the reactor.
///
/// The wire format is bincode. Each accumulator has a sequence number that
/// only goes up, for deduplication and order.
#[derive(Clone)]
pub struct BoundarySender {
    inner: mpsc::Sender<(SourceName, Vec<u8>)>,
    source_name: SourceName,
    /// The sequence counter, which only goes up. All clones share it. It is
    /// also the `events_total` of the accumulator (one boundary per send).
    sequence: Arc<AtomicU64>,
    /// The wall-clock time (Unix milliseconds) of the last successful send,
    /// for freshness. `0` means never. All clones share it.
    last_event_ms: Arc<std::sync::atomic::AtomicI64>,
    /// The current count of events in the buffer, for the kinds with a
    /// buffer (batch, state). `-1` means that this kind has no buffer, or
    /// that nothing tracks it. All clones share it, and so does the
    /// `FreshnessHandle` that the health API reads.
    buffer_depth: Arc<std::sync::atomic::AtomicI64>,
    /// The declared buffer capacity of the kinds with a limit (state
    /// `capacity = N`, batch `max_buffer_size`). `<= 0` means no limit, or no
    /// buffer.
    buffer_capacity: Arc<std::sync::atomic::AtomicI64>,
    /// The most bytes of one value into the accumulator, and of one boundary
    /// to the reactor (CLOACINA-T-1327). 0 means no limit.
    value_max_bytes: u64,
    /// The waiters of the persist barriers of the reactor (CLOACINA-T-1792).
    /// `None` when the other end of the channel is not a reactor of the
    /// scheduler.
    barriers: Option<PersistBarriers>,
}

/// The read-only freshness probe of an accumulator: the count of sends,
/// which only goes up, and the wall-clock time of the last send. It shares
/// them (`Arc`) with the live `BoundarySender`. So the registry and the server
/// can read it with no lock.
#[derive(Clone)]
pub struct FreshnessHandle {
    events_total: Arc<AtomicU64>,
    last_event_ms: Arc<std::sync::atomic::AtomicI64>,
    buffer_depth: Arc<std::sync::atomic::AtomicI64>,
    buffer_capacity: Arc<std::sync::atomic::AtomicI64>,
    /// The waiters of the persist barriers of the reactor. The handle brings
    /// them from the scheduler to the sender (CLOACINA-T-1792).
    barriers: Option<PersistBarriers>,
}

impl Default for FreshnessHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl FreshnessHandle {
    /// A new probe, with counters at zero. Give it to a `BoundarySender` with
    /// `BoundarySender::with_freshness`, and add it to the graph registry.
    pub fn new() -> Self {
        Self {
            events_total: Arc::new(AtomicU64::new(0)),
            last_event_ms: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            buffer_depth: Arc::new(std::sync::atomic::AtomicI64::new(-1)),
            buffer_capacity: Arc::new(std::sync::atomic::AtomicI64::new(-1)),
            barriers: None,
        }
    }

    /// A new probe for an accumulator of the reactor that answers `barriers`.
    pub(crate) fn of_reactor(barriers: PersistBarriers) -> Self {
        Self {
            barriers: Some(barriers),
            ..Self::new()
        }
    }

    /// The total of boundaries sent since the load. It only goes up.
    pub fn events_total(&self) -> u64 {
        self.events_total.load(Ordering::Relaxed)
    }
    /// The Unix time in milliseconds of the last send, or `None` before the
    /// first send.
    pub fn last_event_ms(&self) -> Option<i64> {
        let v = self.last_event_ms.load(Ordering::Relaxed);
        if v > 0 { Some(v) } else { None }
    }
    /// The count of events in the buffer, for the kinds with a buffer (batch,
    /// state). `None` for the kinds with no buffer, and for runtimes from
    /// before the gauge.
    pub fn buffer_depth(&self) -> Option<u64> {
        let v = self.buffer_depth.load(Ordering::Relaxed);
        if v >= 0 { Some(v as u64) } else { None }
    }
    /// The declared buffer capacity of the kinds with a limit, or `None` when
    /// there is no limit or no buffer. The UI shows `depth/capacity`.
    pub fn buffer_capacity(&self) -> Option<u64> {
        let v = self.buffer_capacity.load(Ordering::Relaxed);
        if v > 0 { Some(v as u64) } else { None }
    }
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl BoundarySender {
    /// Makes a sender that sends to `sender` under the name `source_name`, with no value limit.
    pub fn new(sender: mpsc::Sender<(SourceName, Vec<u8>)>, source_name: SourceName) -> Self {
        Self {
            inner: sender,
            source_name,
            sequence: Arc::new(AtomicU64::new(0)),
            last_event_ms: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            buffer_depth: Arc::new(std::sync::atomic::AtomicI64::new(-1)),
            buffer_capacity: Arc::new(std::sync::atomic::AtomicI64::new(-1)),
            value_max_bytes: 0,
            barriers: None,
        }
    }

    /// Makes a sender that shares its `events_total` and its last event with
    /// a `FreshnessHandle` made before. So the registry can read the freshness
    /// of the live accumulator.
    pub fn with_freshness(
        sender: mpsc::Sender<(SourceName, Vec<u8>)>,
        source_name: SourceName,
        freshness: FreshnessHandle,
    ) -> Self {
        Self {
            inner: sender,
            source_name,
            sequence: freshness.events_total.clone(),
            last_event_ms: freshness.last_event_ms.clone(),
            buffer_depth: freshness.buffer_depth.clone(),
            buffer_capacity: freshness.buffer_capacity.clone(),
            value_max_bytes: 0,
            barriers: freshness.barriers.clone(),
        }
    }

    /// Sets the value limit (CLOACINA-T-1327). The runtime drops a larger
    /// event into the accumulator, and the sender does not send a larger
    /// boundary. 0 means no limit, which is what a sender starts with.
    pub fn with_value_limit(mut self, max_bytes: u64) -> Self {
        self.value_max_bytes = max_bytes;
        self
    }

    /// Serializes a boundary and sends it to the reactor. After a successful
    /// send, it adds one to the sequence counter, as one atomic operation. It
    /// counts a boundary over the value limit, and does not send it
    /// (CLOACINA-T-1327).
    ///
    /// # Errors
    /// Returns `Send` when `boundary` does not serialize, or the channel has no receiver.
    /// Returns `ValueTooLarge` when the bytes are over the value limit.
    pub async fn send<T: Serialize>(&self, boundary: &T) -> Result<(), AccumulatorError> {
        let bytes = self.encode(boundary)?;
        self.inner
            .send((self.source_name.clone(), bytes))
            .await
            .map_err(|e| AccumulatorError::Send(format!("channel send failed: {}", e)))?;
        self.count_send();
        Ok(())
    }

    /// Sends a boundary as [`send`](Self::send) does, with a persist barrier
    /// directly behind it (CLOACINA-T-1792). Gives the waiter of the barrier.
    /// It gets its answer when the reactor has the boundary in its stored
    /// state. It closes with no answer when the reactor did not store it.
    ///
    /// Gives `None` when no reactor answers barriers.
    async fn send_with_barrier<T: Serialize>(
        &self,
        boundary: &T,
    ) -> Result<Option<oneshot::Receiver<()>>, AccumulatorError> {
        let Some(ref barriers) = self.barriers else {
            return self.send(boundary).await.map(|()| None);
        };
        let bytes = self.encode(boundary)?;
        // The room for the two comes first. So a reactor that takes the
        // boundary takes its barrier too.
        let mut room = self
            .inner
            .reserve_many(2)
            .await
            .map_err(|e| AccumulatorError::Send(format!("channel send failed: {}", e)))?;
        let (answer, waiter) = oneshot::channel();
        let barrier = SourceName::new(crate::reactor::runtime::PERSIST_BARRIER_SOURCE);
        // The lock covers the two sends. So the barrier of a different
        // accumulator cannot answer this waiter before the boundary is in the
        // channel.
        let mut waiters = barriers.lock().unwrap_or_else(|e| e.into_inner());
        waiters.push_back(answer);
        for message in [(self.source_name.clone(), bytes), (barrier, Vec::new())] {
            if let Some(permit) = room.next() {
                permit.send(message);
            }
        }
        drop(waiters);
        self.count_send();
        Ok(Some(waiter))
    }

    /// Serializes a boundary, and checks the value limit.
    fn encode<T: Serialize>(&self, boundary: &T) -> Result<Vec<u8>, AccumulatorError> {
        let bytes = types::serialize(boundary)
            .map_err(|e| AccumulatorError::Send(format!("serialization failed: {}", e)))?;
        if crate::reactor::limits::over(bytes.len(), self.value_max_bytes) {
            count_value_over_limit(self.source_name.as_str(), "emit");
            return Err(AccumulatorError::ValueTooLarge {
                bytes: bytes.len(),
                limit: self.value_max_bytes,
            });
        }
        Ok(bytes)
    }

    /// Counts one send, and records its time for the freshness probe
    /// (CLOACINA-T-0765).
    fn count_send(&self) {
        self.sequence.fetch_add(1, Ordering::SeqCst);
        self.last_event_ms.store(now_unix_ms(), Ordering::Relaxed);
    }

    /// The source name of this sender.
    pub fn source_name(&self) -> &SourceName {
        &self.source_name
    }

    /// The current sequence number: the number of the last send.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn sequence_number(&self) -> u64 {
        self.sequence.load(Ordering::SeqCst)
    }

    /// Records the current count of events in the buffer, for the health API.
    /// The runtimes with a buffer (batch, state) call it with the Prometheus
    /// gauge.
    pub fn set_buffer_depth(&self, depth: u64) {
        self.buffer_depth
            .store(depth as i64, std::sync::atomic::Ordering::Relaxed);
    }

    /// Records the declared buffer capacity of a kind with a limit. Give a
    /// positive value. A kind with no limit or no buffer does not call it.
    pub fn set_buffer_capacity(&self, capacity: u64) {
        self.buffer_capacity
            .store(capacity as i64, std::sync::atomic::Ordering::Relaxed);
    }

    /// A shared freshness probe (`events_total` and the last event). Add it to
    /// the graph registry, so the health endpoint can report freshness.
    pub fn freshness(&self) -> FreshnessHandle {
        FreshnessHandle {
            events_total: self.sequence.clone(),
            last_event_ms: self.last_event_ms.clone(),
            buffer_depth: self.buffer_depth.clone(),
            buffer_capacity: self.buffer_capacity.clone(),
            barriers: self.barriers.clone(),
        }
    }
}

#[cfg(feature = "test-support")]
impl BoundarySender {
    /// Makes a sender with a given first sequence number, to recover after a
    /// restart.
    pub fn with_sequence(
        sender: mpsc::Sender<(SourceName, Vec<u8>)>,
        source_name: SourceName,
        start_sequence: u64,
    ) -> Self {
        Self {
            inner: sender,
            source_name,
            sequence: Arc::new(AtomicU64::new(start_sequence)),
            last_event_ms: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            buffer_depth: Arc::new(std::sync::atomic::AtomicI64::new(-1)),
            buffer_capacity: Arc::new(std::sync::atomic::AtomicI64::new(-1)),
            value_max_bytes: 0,
            barriers: None,
        }
    }
}

/// The configuration of the accumulator runtime.
pub struct AccumulatorRuntimeConfig {
    /// The capacity of the merge channel, which gives back pressure.
    pub merge_channel_capacity: usize,
}

impl Default for AccumulatorRuntimeConfig {
    fn default() -> Self {
        Self {
            merge_channel_capacity: 1024,
        }
    }
}

/// Runs an accumulator. A processor on the current task reads the socket
/// channel, and the merge channel of the event source when there is one. The
/// event source runs on a task of its own. The diagrams show the flow of
/// events.
///
/// Socket-only mode (no event source):
/// ```text
/// ┌─────────────────┐     ┌─────────────────┐
/// │  Socket task     │──→  │  Processor task  │──→ BoundarySender ──→ Reactor
/// │  (always active) │     │  (calls process) │
/// └─────────────────┘     └─────────────────┘
/// ```
///
/// With an event source (use [`accumulator_runtime_with_source`]):
/// ```text
/// ┌─────────────────┐
/// │  Event source    │──→ mpsc<Event> ──┐
/// │  (pulls events)  │                  │     ┌─────────────────┐
/// └─────────────────┘                  ├────→│  Processor task  │──→ BoundarySender ──→ Reactor
/// ┌─────────────────┐                  │     │  (calls process) │
/// │  Socket task     │──→ mpsc<Event> ──┘     └─────────────────┘
/// │  (always active) │
/// └─────────────────┘
/// ```
pub async fn accumulator_runtime<A: Accumulator>(
    acc: A,
    ctx: AccumulatorContext,
    socket_rx: mpsc::Receiver<Vec<u8>>,
    config: AccumulatorRuntimeConfig,
) {
    accumulator_runtime_inner::<A, NoEventSource>(acc, ctx, socket_rx, config, None).await
}

/// Runs an accumulator with an active event source that pulls events from an
/// external system. The event source runs on its own task. It pushes raw bytes
/// into the merge channel, at the same time as the socket receiver takes
/// events.
pub async fn accumulator_runtime_with_source<A, S>(
    acc: A,
    ctx: AccumulatorContext,
    socket_rx: mpsc::Receiver<Vec<u8>>,
    config: AccumulatorRuntimeConfig,
    source: S,
) where
    A: Accumulator,
    S: EventSource,
{
    accumulator_runtime_inner(acc, ctx, socket_rx, config, Some(source)).await
}

/// The type that stands for an event source when there is none.
struct NoEventSource;

#[async_trait::async_trait]
impl EventSource for NoEventSource {
    async fn run(
        self,
        _events: mpsc::Sender<Vec<u8>>,
        _shutdown: watch::Receiver<bool>,
    ) -> Result<(), AccumulatorError> {
        std::future::pending().await
    }
}

/// The runtime that `accumulator_runtime` and
/// `accumulator_runtime_with_source` share.
// Cognitive complexity 50 (limit 25), 22 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn accumulator_runtime_inner<A: Accumulator, S: EventSource>(
    mut acc: A,
    ctx: AccumulatorContext,
    socket_rx: mpsc::Receiver<Vec<u8>>,
    config: AccumulatorRuntimeConfig,
    event_source: Option<S>,
) {
    // Report starting health
    set_health(&ctx, AccumulatorHealth::Starting);

    // Passthrough/stream accumulators don't buffer — seed the gauge at 0 so
    // dashboards have a stable series per (graph, accumulator).
    set_accumulator_buffer_depth(&ctx, 0.0);

    // Kind label is fixed at runtime startup: with an event source we are
    // stream-backed, otherwise passthrough. Hardcoded into the bounded enum
    // documented on `cloacina_accumulator_events_total`.
    let kind: &'static str = if event_source.is_some() {
        "stream"
    } else {
        "passthrough"
    };

    // Initialize — may restore state from checkpoint
    if let Err(e) = acc.init(&ctx).await {
        tracing::error!(name = %ctx.name, "accumulator init failed: {}", e);
        return;
    }

    // Create merge channel — carries raw bytes from all sources
    let (event_tx, mut event_rx) = mpsc::channel::<Vec<u8>>(config.merge_channel_capacity);

    // CLOACINA-T-1323: how the source learns what is stored.
    let mut source_events = event_source
        .as_ref()
        .and_then(|source| source.ack())
        .map(|ack| SourceEvents::new(ack, &ctx));

    // The task of the event source. A drop of the set stops it, so the source
    // never outlives the runtime (CLOACINA-T-1402).
    let mut source_task = tokio::task::JoinSet::new();
    // The source has its own signal. It ends after the last answers of the
    // reactor, so it can still commit them.
    let (stop_source, shutdown_source) = shutdown_signal();
    if let Some(source) = event_source {
        set_health(&ctx, AccumulatorHealth::Connecting);
        let event_tx_source = event_tx.clone();
        let name_source = ctx.name.clone();
        source_task.spawn(async move {
            match source.run(event_tx_source, shutdown_source).await {
                Ok(()) => tracing::debug!(name = %name_source, "event source completed"),
                Err(e) => tracing::error!(name = %name_source, "event source failed: {}", e),
            }
        });
        // Advance past Connecting to Live now that the source task is running.
        // The reactor's startup gate only proceeds once every accumulator
        // reports Live/SocketOnly; a stream accumulator that stayed Connecting
        // gated the reactor forever, so it never consumed the boundaries the
        // source delivered (CLOACINA-T-0715). Optimistic + symmetric with the
        // socket path below, which reports SocketOnly before any data arrives;
        // the degraded-mode monitor downgrades health if the source later fails.
        set_health(&ctx, AccumulatorHealth::Live);
    } else {
        set_health(&ctx, AccumulatorHealth::SocketOnly);
    }

    // The socket channel is read by the processor itself, not through the
    // merge channel, so the processor knows which events came from it
    // (CLOACINA-T-1320).
    drop(event_tx);
    let mut socket_rx = socket_rx;
    let mut source_open = true;

    // Processor task (runs on current task — owns &mut acc)
    let mut shutdown_proc = ctx.shutdown.clone();
    loop {
        let (event, from_socket) = tokio::select! {
            event = event_rx.recv(), if source_open => match event {
                Some(event) => (event, false),
                None => {
                    source_open = false;
                    continue;
                }
            },
            Some(event) = socket_rx.recv() => (event, true),
            stored = SourceEvents::oldest_answer(&mut source_events) => {
                if let Some(ref mut events) = source_events {
                    events.settle_oldest(&ctx, stored);
                }
                continue;
            }
            _ = shutdown_proc.changed() => {
                tracing::debug!(name = %ctx.name, "processor task shutting down");
                break;
            }
        };
        // CLOACINA-T-1327: an event over the value limit is dropped. It still
        // counts as taken, so the acks of the events after it go on.
        let at = if from_socket { "socket" } else { "source" };
        let with_answer = !from_socket && source_events.as_ref().is_some_and(|e| e.wait);
        let mut answer = None;
        if !drops_oversized_event(&ctx, event.len(), at) {
            let emit_started = std::time::Instant::now();
            if let Some(boundary) = acc.process(event) {
                match send_for_answer(&ctx, &boundary, with_answer).await {
                    Ok(waiter) => {
                        answer = waiter;
                        persist_boundary(&ctx, &boundary).await;
                    }
                    // No reactor got the event, so it does not count as taken.
                    // The count of a source covers each event before it, so no
                    // later event can count either: the loop ends.
                    Err(Sent::Stopped) => break,
                    Err(_) => {}
                }
            }
            let saved = acc.save_state(&ctx).await;
            if let Some(ref mut events) = source_events {
                events.state_saved = saved.is_ok();
            }
            if let Err(e) = saved {
                tracing::warn!(name = %ctx.name, "accumulator state save failed: {}", e);
                record_accumulator_persist_failure(&ctx, "checkpoint");
            }
            record_accumulator_event(&ctx, kind, emit_started);
        }
        if from_socket {
            socket_event_consumed(&ctx);
        } else if let Some(ref mut events) = source_events {
            events.took_one(&ctx, answer);
        }
    }
    if let Some(ref mut events) = source_events {
        events.settle_all(&ctx).await;
    }

    // A source that waits in a send to the full merge channel goes on when the
    // receiver is gone. With no shutdown signal (the reactor is gone), nothing
    // else tells an idle source to end.
    drop(event_rx);
    drop(socket_rx);
    let _ = stop_source.send(true);
    if !*ctx.shutdown.borrow() {
        source_task.abort_all();
    }
    while source_task.join_next().await.is_some() {}
}

/// The events of a stream source that the accumulator took (CLOACINA-T-1794).
/// The source gets the count of an event when the stored state of the reactor
/// has its boundary. So a kill loses no event: the source reads each one again
/// that the state does not have.
struct SourceEvents {
    ack: Arc<dyn SourceAck>,
    /// How many events the accumulator took.
    taken: u64,
    /// Whether the count of an event waits for the answer of the reactor. Not
    /// with no store, or with no reactor that answers. Not with the store of a
    /// graph runner: it keeps each count until the next checkpoint.
    wait: bool,
    /// The count after each boundary with no answer, the oldest first.
    waiting: VecDeque<(u64, oneshot::Receiver<()>)>,
    /// Whether the newest answer said that the reactor stored its state.
    reactor_stored: bool,
    /// Whether the last save of the own state of the accumulator succeeded.
    state_saved: bool,
}

impl SourceEvents {
    fn new(ack: Arc<dyn SourceAck>, ctx: &AccumulatorContext) -> Self {
        let wait = ctx.output.barriers.is_some()
            && ctx
                .checkpoint
                .as_ref()
                .is_some_and(|handle| !handle.store().stores_at_a_checkpoint());
        Self {
            ack,
            taken: 0,
            wait,
            waiting: VecDeque::new(),
            reactor_stored: true,
            state_saved: true,
        }
    }

    /// Counts one event, with the waiter of its boundary when it has one.
    fn took_one(&mut self, ctx: &AccumulatorContext, answer: Option<oneshot::Receiver<()>>) {
        self.taken += 1;
        if let Some(answer) = answer {
            self.waiting.push_back((self.taken, answer));
        } else if let Some((count, _)) = self.waiting.back_mut() {
            // An event with no boundary is safe with the event before it.
            *count = self.taken;
        } else {
            self.tell(ctx, self.taken);
        }
    }

    /// Waits for the answer to the oldest boundary. Gives false when the
    /// reactor did not store it. With no boundary that waits, it waits for
    /// ever.
    async fn oldest_answer(events: &mut Option<Self>) -> bool {
        match events.as_mut().and_then(|e| e.waiting.front_mut()) {
            Some((_, answer)) => answer.await.is_ok(),
            None => std::future::pending().await,
        }
    }

    /// Takes the oldest boundary off. The next stored state of the reactor has
    /// each boundary before it too. So after a failed write, the next count
    /// covers this event.
    fn settle_oldest(&mut self, ctx: &AccumulatorContext, stored: bool) {
        if let Some((count, _)) = self.waiting.pop_front() {
            self.reactor_stored = stored;
            self.tell(ctx, count);
        }
    }

    /// Waits at the end of the accumulator for the last answers.
    async fn settle_all(&mut self, ctx: &AccumulatorContext) {
        let _ = tokio::time::timeout(ANSWER_WAIT, async {
            while let Some((_, answer)) = self.waiting.front_mut() {
                let stored = answer.await.is_ok();
                self.settle_oldest(ctx, stored);
            }
        })
        .await;
    }

    /// Tells the source that the first `count` events are safe, unless a write
    /// failed.
    fn tell(&self, ctx: &AccumulatorContext, count: u64) {
        if !self.wait || (self.reactor_stored && self.state_saved) {
            source_event_consumed(ctx, count, &self.ack);
        }
    }
}

/// Makes a shutdown signal pair.
pub fn shutdown_signal() -> (watch::Sender<bool>, watch::Receiver<bool>) {
    watch::channel(false)
}

// =============================================================================
// Polling Accumulator
// =============================================================================

/// A polling accumulator calls an async poll function at an interval. The
/// function reads a data source that does not push: a database, an API or a
/// configuration file.
///
/// The poll gives `Option<Output>`. `Some` sends a boundary, and `None` means
/// "no change".
#[async_trait::async_trait]
pub trait PollingAccumulator: Send + 'static {
    /// The typed boundary that the accumulator makes for the reactor.
    type Output: Serialize + DeserializeOwned + Send + 'static;

    /// Polls the data source. The runtime calls it on each timer tick. Give
    /// `Some(output)` to send a boundary, or `None` to send nothing.
    async fn poll(&mut self) -> Option<Self::Output>;

    /// The poll interval.
    fn interval(&self) -> std::time::Duration;
}

/// Sends the last poll output of the checkpoint to the reactor, at the
/// start of a polling accumulator. A failure goes to the log.
async fn emit_restored_poll_output<T: Serialize + DeserializeOwned>(ctx: &AccumulatorContext) {
    let Some(output) = load_poll_checkpoint::<T>(ctx).await else {
        return;
    };
    tracing::info!(name = %ctx.name, "polling accumulator restored last output from checkpoint");
    send_boundary(ctx, &output).await;
}

/// The last poll output of the checkpoint of a polling accumulator. `None`
/// with no checkpoint, with no stored output, or when the load fails; a
/// failure goes to the log.
async fn load_poll_checkpoint<T: DeserializeOwned>(ctx: &AccumulatorContext) -> Option<T> {
    let handle = ctx.checkpoint.as_ref()?;
    match handle.load::<T>().await {
        Ok(output) => output,
        Err(e) => {
            tracing::warn!(name = %ctx.name, "failed to load polling checkpoint: {}", e);
            None
        }
    }
}

/// Sends one poll output as the boundary. When the send succeeds, it stores
/// the boundary and saves the output as the checkpoint. Gives false when the
/// accumulator must stop.
async fn emit_poll_output<T: Serialize>(ctx: &AccumulatorContext, output: &T) -> bool {
    match send_boundary(ctx, output).await {
        Sent::Delivered => {}
        Sent::Dropped => return true,
        Sent::Stopped => return false,
    }
    persist_boundary(ctx, output).await;
    // Checkpoint the last successful poll output
    if let Some(ref handle) = ctx.checkpoint
        && let Err(e) = handle.save(output).await
    {
        tracing::warn!(name = %ctx.name, "polling checkpoint save failed: {}", e);
        record_accumulator_persist_failure(ctx, "checkpoint");
    }
    true
}

/// One poll of a polling accumulator, and the send of its output. At
/// shutdown the function drops a poll that is still out: its value would
/// have no reactor to go to. Gives false when the accumulator must stop.
async fn poll_once<P: PollingAccumulator>(
    poller: &mut P,
    ctx: &AccumulatorContext,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    let emit_started = std::time::Instant::now();
    let polled = tokio::select! {
        polled = poller.poll() => polled,
        _ = shutdown.changed() => {
            tracing::debug!(name = %ctx.name, "polling accumulator shutting down during a poll");
            return false;
        }
    };
    if let Some(output) = polled {
        if !emit_poll_output(ctx, &output).await {
            return false;
        }
        record_accumulator_event(ctx, "polling", emit_started);
    }
    true
}

/// Sends a JSON event of the socket of a polling accumulator as the
/// boundary, and stores the boundary when the send succeeds. A failure
/// goes to the log. Gives false when the accumulator must stop.
async fn emit_socket_output<T: Serialize + DeserializeOwned>(
    ctx: &AccumulatorContext,
    bytes: &[u8],
) -> bool {
    match serde_json::from_slice::<T>(bytes) {
        Ok(output) => match send_boundary(ctx, &output).await {
            Sent::Delivered => persist_boundary(ctx, &output).await,
            Sent::Dropped => {}
            Sent::Stopped => return false,
        },
        Err(e) => {
            tracing::warn!(name = %ctx.name, "socket deserialize error: {}", e);
        }
    }
    true
}

/// Runs a polling accumulator as a loop on a timer.
///
/// On each tick, it calls `poll()`. On `Some`, it serializes and sends the
/// boundary. It also takes socket events, as a passthrough does, so external
/// pushes still work.
pub async fn polling_accumulator_runtime<P: PollingAccumulator>(
    mut poller: P,
    ctx: AccumulatorContext,
    socket_rx: mpsc::Receiver<Vec<u8>>,
) {
    set_health(&ctx, AccumulatorHealth::Starting);
    // Polling accumulators don't buffer — emit a stable 0 series for dashboards.
    set_accumulator_buffer_depth(&ctx, 0.0);

    // Restore last poll output from checkpoint and emit to reactor
    emit_restored_poll_output::<P::Output>(&ctx).await;

    let interval = poller.interval();
    let mut timer = tokio::time::interval(interval);
    // One poll at a time: an interval that passes while a poll runs is
    // skipped, never queued (CLOACINA-T-1156; a poll on an agent can take
    // longer than its interval).
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Skip the first immediate tick — we want to wait one interval before first poll
    timer.tick().await;

    // Polling accumulators are Live once the timer starts
    set_health(&ctx, AccumulatorHealth::Live);

    let mut shutdown = ctx.shutdown.clone();
    let mut socket_rx = socket_rx;

    loop {
        tokio::select! {
            _ = timer.tick() => {
                if !poll_once(&mut poller, &ctx, &mut shutdown).await {
                    break;
                }
            }
            Some(bytes) = socket_rx.recv() => {
                if drops_oversized_event(&ctx, bytes.len(), "socket") {
                    socket_event_consumed(&ctx);
                    continue;
                }
                let emit_started = std::time::Instant::now();
                if !emit_socket_output::<P::Output>(&ctx, &bytes).await {
                    break;
                }
                record_accumulator_event(&ctx, "polling", emit_started);
                socket_event_consumed(&ctx);
            }
            _ = shutdown.changed() => {
                tracing::debug!(name = %ctx.name, "polling accumulator shutting down");
                break;
            }
        }
    }
}

// =============================================================================
// Batch Accumulator
// =============================================================================

/// A batch accumulator keeps the events that come in, in a buffer. On a
/// flush, it processes them all at once and sends one boundary with the
/// result of the batch.
///
/// A flush occurs on:
/// - The flush interval of the timer.
/// - The buffer size threshold (optional).
/// - Shutdown, when the accumulator has no store. With a store, the events
///   stay in it, and the next start takes them.
#[async_trait::async_trait]
pub trait BatchAccumulator: Send + 'static {
    /// The typed boundary that the accumulator makes from the batch.
    type Output: Serialize + Send + 'static;

    /// Processes a batch of raw event bytes, and can make a boundary. The
    /// implementor owns the deserialization: the runtime does not know the
    /// format. The runtime calls it on a flush, and never with an empty
    /// batch.
    fn process_batch(&mut self, events: Vec<Vec<u8>>) -> Option<Self::Output>;
}

/// The configuration of the batch accumulator runtime.
#[derive(Default)]
pub struct BatchAccumulatorConfig {
    /// The optional flush interval of the timer. With `None`, the runtime
    /// flushes only on a signal or at the size threshold.
    pub flush_interval: Option<std::time::Duration>,
    /// Optional: flush when the buffer gets to this size.
    pub max_buffer_size: Option<usize>,
}

/// Makes a flush signal pair for a batch accumulator.
///
/// The caller keeps the sender and uses it to cause a flush. Give the receiver
/// to `batch_accumulator_runtime`.
pub fn flush_signal() -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
    mpsc::channel(16)
}

/// Runs a batch accumulator. It keeps events in a buffer, and flushes on a
/// signal, on the timer, or at the size threshold.
///
/// A message on `flush_rx` flushes at once; the caller that holds the sender
/// decides when. A packaged batch accumulator flushes on its timer and its
/// size threshold only: no reactor sends on this channel.
// Cognitive complexity 43 (limit 25), 22 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn batch_accumulator_runtime<B: BatchAccumulator>(
    mut acc: B,
    ctx: AccumulatorContext,
    socket_rx: mpsc::Receiver<Vec<u8>>,
    mut flush_rx: mpsc::Receiver<()>,
    config: BatchAccumulatorConfig,
) {
    set_health(&ctx, AccumulatorHealth::Starting);
    set_accumulator_buffer_depth(&ctx, 0.0);
    // CLOACINA-T-0744: surface the bounded flush threshold as the buffer
    // capacity so the health API can render fill (`depth/capacity`).
    if let Some(cap) = config.max_buffer_size {
        ctx.output.set_buffer_capacity(cap as u64);
    }

    let mut buffer = BatchBuffer::restore(&ctx).await;
    set_accumulator_buffer_depth(&ctx, buffer.events.len() as f64);

    // Create timer only if interval is configured
    let mut timer = config.flush_interval.map(tokio::time::interval);
    if let Some(ref mut t) = timer {
        // Skip the first immediate tick
        t.tick().await;
    }

    // Batch accumulators are Live once ready to receive events
    set_health(&ctx, AccumulatorHealth::Live);

    let mut shutdown = ctx.shutdown.clone();
    let mut socket_rx = socket_rx;

    loop {
        tokio::select! {
            Some(bytes) = socket_rx.recv() => {
                if drops_oversized_event(&ctx, bytes.len(), "socket") {
                    socket_event_consumed(&ctx);
                    continue;
                }
                buffer.events.push(bytes);
                set_accumulator_buffer_depth(&ctx, buffer.events.len() as f64);
                // Persist buffer snapshot for crash resilience
                buffer.store(&ctx).await;
                // The snapshot holds the event: it is taken, also when the
                // flush below does not get to the reactor.
                socket_event_consumed(&ctx);
                // Check size threshold
                if config.max_buffer_size.is_some_and(|max| buffer.events.len() >= max)
                    && !flush_batch(&mut acc, &mut buffer, &ctx).await
                {
                    break;
                }
            }
            Some(()) = flush_rx.recv() => {
                if !flush_batch(&mut acc, &mut buffer, &ctx).await {
                    break;
                }
            }
            _ = async {
                match timer.as_mut() {
                    Some(t) => t.tick().await,
                    None => std::future::pending().await,
                }
            } => {
                if !flush_batch(&mut acc, &mut buffer, &ctx).await {
                    break;
                }
            }
            safe = buffer.oldest_answer() => {
                buffer.settle_oldest(safe);
                buffer.store(&ctx).await;
            }
            _ = shutdown.changed() => {
                tracing::debug!(name = %ctx.name, "batch accumulator shutting down");
                break;
            }
        }
    }
    stop_batch(&mut acc, &mut buffer, &ctx).await;
}

/// How long an accumulator waits at shutdown for the reactor to store the
/// boundaries that it sent. An event with no answer goes out again at the next
/// start.
const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The events of a batch accumulator (CLOACINA-T-1792). The stored snapshot
/// holds each event that no stored state of the reactor holds: the sent batches
/// with no answer, then the buffer. So a kill loses no event, and a restart
/// does not send a batch that the reactor has.
#[derive(Default)]
struct BatchBuffer {
    /// The events of the next batch.
    events: Vec<Vec<u8>>,
    /// The batches that the reactor got and did not store yet, the oldest
    /// first.
    sent: VecDeque<SentBatch>,
    /// The events of the sent batches that the reactor could not store. They
    /// leave the snapshot with the next batch that it stores.
    not_stored: Vec<Vec<u8>>,
    /// Whether the store has the snapshot.
    in_store: bool,
}

/// One batch that the reactor got.
struct SentBatch {
    events: Vec<Vec<u8>>,
    /// Gets the answer when the stored state of the reactor has the batch.
    answer: oneshot::Receiver<()>,
}

impl BatchBuffer {
    /// Loads the events of the snapshot, when the accumulator has a store.
    async fn restore(ctx: &AccumulatorContext) -> Self {
        let mut buffer = Self::default();
        let Some(ref handle) = ctx.checkpoint else {
            return buffer;
        };
        match handle.load::<Vec<Vec<u8>>>().await {
            Ok(events) => {
                buffer.in_store = true;
                buffer.events = events.unwrap_or_default();
                if !buffer.events.is_empty() {
                    tracing::info!(name = %ctx.name, events = buffer.events.len(), "batch buffer restored from checkpoint");
                }
            }
            Err(e) => {
                tracing::warn!(name = %ctx.name, "failed to load batch checkpoint: {}", e);
            }
        }
        buffer
    }

    /// Writes the snapshot to the store. A failure goes to the log and a
    /// counter.
    async fn store(&mut self, ctx: &AccumulatorContext) {
        let Some(ref handle) = ctx.checkpoint else {
            return;
        };
        let snapshot: Vec<&Vec<u8>> = self
            .not_stored
            .iter()
            .chain(self.sent.iter().flat_map(|batch| &batch.events))
            .chain(&self.events)
            .collect();
        let saved = handle.save(&snapshot).await;
        self.in_store = saved.is_ok();
        if let Err(e) = saved {
            tracing::warn!(name = %ctx.name, "batch buffer checkpoint failed: {}", e);
            record_accumulator_persist_failure(ctx, "batch_buffer");
        }
    }

    /// Waits for the answer to the oldest sent batch. Gives false when the
    /// reactor did not store the batch. With no sent batch, it waits for ever.
    async fn oldest_answer(&mut self) -> bool {
        match self.sent.front_mut() {
            Some(batch) => (&mut batch.answer).await.is_ok(),
            None => std::future::pending().await,
        }
    }

    /// Takes the oldest sent batch off. Its events stay in the snapshot when
    /// they are not `safe` in the stored state of the reactor.
    fn settle_oldest(&mut self, safe: bool) {
        if let Some(batch) = self.sent.pop_front()
            && !safe
        {
            self.not_stored.extend(batch.events);
        }
    }
}

/// Ends a batch accumulator. With a store, the events in the buffer stay in
/// it for the next start. It waits for the answers of the sent batches, so
/// that the next start does not send them again. With no store, or after a
/// failed write, it flushes the buffer.
async fn stop_batch<B: BatchAccumulator>(
    acc: &mut B,
    buffer: &mut BatchBuffer,
    ctx: &AccumulatorContext,
) {
    if !buffer.in_store {
        flush_batch(acc, buffer, ctx).await;
    }
    if buffer.sent.is_empty() {
        return;
    }
    let _ = tokio::time::timeout(ANSWER_WAIT, async {
        while !buffer.sent.is_empty() {
            let safe = buffer.oldest_answer().await;
            buffer.settle_oldest(safe);
        }
    })
    .await;
    buffer.store(ctx).await;
}

/// Tells the store of the accumulator that the accumulator took one event of
/// the socket channel all the way (CLOACINA-T-1320).
fn socket_event_consumed(ctx: &AccumulatorContext) {
    if let Some(ref handle) = ctx.checkpoint {
        handle
            .store()
            .event_consumed(handle.graph_name(), handle.accumulator_name());
    }
}

/// Tells the store of the accumulator about the first `taken` events of its
/// stream source (CLOACINA-T-1323). They are safe, or, in a graph runner, taken
/// all the way. With no store, nothing keeps the count, so the function tells
/// the source at once.
fn source_event_consumed(ctx: &AccumulatorContext, taken: u64, ack: &Arc<dyn SourceAck>) {
    match ctx.checkpoint {
        Some(ref handle) => handle.store().source_event_consumed(
            handle.graph_name(),
            handle.accumulator_name(),
            taken,
            ack,
        ),
        None => ack.durable(taken),
    }
}

/// Flushes the buffer through the batch accumulator, and sends the boundary
/// that it makes, if any. Gives false when the accumulator must stop. With a
/// store, the batch then goes back to the buffer.
async fn flush_batch<B: BatchAccumulator>(
    acc: &mut B,
    buffer: &mut BatchBuffer,
    ctx: &AccumulatorContext,
) -> bool {
    if buffer.events.is_empty() {
        return true;
    }
    let emit_started = std::time::Instant::now();
    let batch = std::mem::take(&mut buffer.events);
    let count = batch.len();
    // With a store, the snapshot keeps the batch after the flush.
    let kept = ctx.checkpoint.as_ref().map(|_| batch.clone());
    if let Some(output) = acc.process_batch(batch) {
        match send_for_answer(ctx, &output, ctx.checkpoint.is_some()).await {
            Ok(answer) => {
                tracing::debug!(name = %ctx.name, events = count, "batch flushed");
                persist_boundary(ctx, &output).await;
                if let (Some(events), Some(answer)) = (kept, answer) {
                    let mut all = std::mem::take(&mut buffer.not_stored);
                    all.extend(events);
                    buffer.sent.push_back(SentBatch {
                        events: all,
                        answer,
                    });
                }
            }
            Err(Sent::Stopped) => {
                buffer.events = kept.unwrap_or_default();
                return false;
            }
            Err(_) => {}
        }
    }
    set_accumulator_buffer_depth(ctx, 0.0);
    // The snapshot has the batch until the reactor answers. A batch with no
    // answer to come (no output, a refused boundary, no reactor) leaves it now.
    if buffer.sent.is_empty() {
        buffer.store(ctx).await;
    }
    // One emit_total + emit_duration per flush — operators see flush rate
    // and per-flush latency, while `cloacina_accumulator_buffer_depth` shows
    // the size that drove the flush.
    record_accumulator_event(ctx, "batch", emit_started);
    true
}

// =============================================================================
// Internal helpers
// =============================================================================

/// How the send of a boundary ended.
enum Sent {
    /// The channel of the reactor took the boundary.
    Delivered,
    /// The boundary cannot go to a reactor: it does not serialize, or it is
    /// over the value limit. Its event goes away, and the accumulator goes on.
    Dropped,
    /// No reactor takes the boundary: the shutdown signal came while the
    /// channel was full, or the reactor ended. The accumulator must stop.
    Stopped,
}

/// Sends a boundary to the reactor, and waits for room in its channel. The
/// shutdown signal ends the wait, so a reactor that takes nothing does not
/// hold the accumulator (CLOACINA-T-1402). A failure goes to the log.
async fn send_boundary<T: Serialize>(ctx: &AccumulatorContext, boundary: &T) -> Sent {
    match until_shutdown(ctx, ctx.output.send(boundary)).await {
        Ok(()) => Sent::Delivered,
        Err(failed) => failed,
    }
}

/// Sends a boundary as [`send_boundary`] does. Gives the waiter of
/// [`BoundarySender::send_with_barrier`] when `with_answer` is true.
async fn send_for_answer<T: Serialize>(
    ctx: &AccumulatorContext,
    boundary: &T,
    with_answer: bool,
) -> Result<Option<oneshot::Receiver<()>>, Sent> {
    if !with_answer {
        return until_shutdown(ctx, ctx.output.send(boundary))
            .await
            .map(|()| None);
    }
    until_shutdown(ctx, ctx.output.send_with_barrier(boundary)).await
}

/// Waits for a send, or for the shutdown signal.
async fn until_shutdown<T>(
    ctx: &AccumulatorContext,
    send: impl Future<Output = Result<T, AccumulatorError>>,
) -> Result<T, Sent> {
    let sent = tokio::select! {
        // The send first: a boundary that has room goes out at shutdown too.
        biased;
        sent = send => sent,
        _ = shutdown_came(ctx.shutdown.clone()) => return Err(Sent::Stopped),
    };
    sent.map_err(|e| send_failed(ctx, &e))
}

/// Waits for the shutdown signal, or for the drop of its sender.
async fn shutdown_came(mut shutdown: watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stop| *stop).await;
}

/// Logs why a boundary did not go out. A closed channel tells that the reactor
/// ended.
fn send_failed(ctx: &AccumulatorContext, error: &dyn std::fmt::Display) -> Sent {
    if ctx.output.inner.is_closed() {
        tracing::warn!(name = %ctx.name, "the reactor ended, the accumulator stops: {error}");
        return Sent::Stopped;
    }
    tracing::error!(name = %ctx.name, "boundary send failed: {error}");
    Sent::Dropped
}

/// Sets the health state. It does nothing when the accumulator has no health
/// channel.
fn set_health(ctx: &AccumulatorContext, health: AccumulatorHealth) {
    if let Some(ref sender) = ctx.health {
        let _ = sender.send(health);
    }
}

/// Adds one to
/// `cloacina_accumulator_persist_failures_total{graph,accumulator,kind}`, with
/// the label `kind ∈ {checkpoint, boundary, batch_buffer}`. Before, a failed
/// state write made no sound (`let _ = persist_*`, OPS-15).
fn record_accumulator_persist_failure(ctx: &AccumulatorContext, kind: &'static str) {
    metrics::counter!(
        "cloacina_accumulator_persist_failures_total",
        "graph" => graph_label(ctx),
        "accumulator" => ctx.name.clone(),
        "kind" => kind,
    )
    .increment(1);
}

/// Gives the `graph` metric label of an accumulator. With a checkpoint handle
/// (a deployment with a store), the label is the graph name. With no store
/// (embedded use, tests), the label is `embedded`. So the set of label values
/// stays small.
fn graph_label(ctx: &AccumulatorContext) -> String {
    ctx.checkpoint
        .as_ref()
        .map(|c| c.graph_name().to_string())
        .unwrap_or_else(|| "embedded".to_string())
}

/// Records one accumulator event and the time to process it. Each runtime
/// calls it once for each processed event. The runtime sets `kind`
/// (`passthrough`, `stream`, `polling` or `batch`).
fn record_accumulator_event(
    ctx: &AccumulatorContext,
    kind: &'static str,
    emit_started: std::time::Instant,
) {
    let graph = graph_label(ctx);
    metrics::counter!(
        "cloacina_accumulator_events_total",
        "graph" => graph.clone(),
        "accumulator" => ctx.name.clone(),
        "kind" => kind,
    )
    .increment(1);
    metrics::histogram!(
        "cloacina_accumulator_emit_duration_seconds",
        "graph" => graph,
        "accumulator" => ctx.name.clone(),
    )
    .record(emit_started.elapsed().as_secs_f64());
}

/// Records an event that an accumulator drops because it cannot read it
/// (CLOACINA-T-1210). It writes a warning log with the accumulator name, its
/// kind and the error. It adds one to
/// `cloacina_accumulator_events_dropped_total{accumulator, kind}`. The code
/// of the accumulator macros calls this when an event does not deserialize
/// to the event type of the accumulator.
pub fn record_dropped_event(accumulator: &str, kind: &'static str, error: &dyn std::fmt::Display) {
    tracing::warn!(
        accumulator = %accumulator,
        kind,
        "accumulator '{}' dropped an event it cannot read: {}",
        accumulator,
        error
    );
    metrics::counter!(
        "cloacina_accumulator_events_dropped_total",
        "accumulator" => accumulator.to_string(),
        "kind" => kind,
    )
    .increment(1);
}

/// Whether an event of `bytes` that came in at `at` (`socket` or `source`) is
/// over the value limit of the accumulator (CLOACINA-T-1327). The runtime
/// drops such an event. This function logs the accumulator name and the size,
/// and counts the event.
fn drops_oversized_event(ctx: &AccumulatorContext, bytes: usize, at: &'static str) -> bool {
    let limit = ctx.output.value_max_bytes;
    if !crate::reactor::limits::over(bytes, limit) {
        return false;
    }
    tracing::warn!(
        accumulator = %ctx.name,
        bytes,
        limit,
        at,
        "accumulator '{}' dropped a value of {} bytes: the limit is {} bytes. \
         Pass large data as a pointer, or raise {}",
        ctx.name,
        bytes,
        limit,
        crate::reactor::limits::VALUE_SETTING
    );
    count_value_over_limit(&ctx.name, at);
    true
}

/// One count of `cloacina_accumulator_values_over_limit_total{accumulator,
/// at}` (CLOACINA-T-1327). `at` is where the runtime refused the value:
/// `socket` or `source` for an event into the accumulator, `emit` for a
/// boundary to the reactor.
fn count_value_over_limit(accumulator: &str, at: &'static str) {
    metrics::counter!(
        "cloacina_accumulator_values_over_limit_total",
        "accumulator" => accumulator.to_string(),
        "at" => at,
    )
    .increment(1);
}

/// Updates the `cloacina_accumulator_buffer_depth` gauge. Only batch and state
/// accumulators have a real buffer. The other kinds report `0` from the start
/// of the runtime. So dashboards see one series for each
/// `(graph, accumulator)`.
fn set_accumulator_buffer_depth(ctx: &AccumulatorContext, depth: f64) {
    metrics::gauge!(
        "cloacina_accumulator_buffer_depth",
        "graph" => graph_label(ctx),
        "accumulator" => ctx.name.clone(),
    )
    .set(depth);
    // CLOACINA-T-0744: mirror into the freshness probe so the polled health API
    // reports the same gauge the Prometheus series carries.
    ctx.output.set_buffer_depth(depth as u64);
}

/// Stores the last sent boundary with its sequence number. A failure goes to
/// the log and a counter.
async fn persist_boundary<T: Serialize>(ctx: &AccumulatorContext, boundary: &T) {
    if let Some(ref handle) = ctx.checkpoint {
        let bytes = match types::serialize(boundary) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(name = %ctx.name, "boundary persistence serialization failed: {}", e);
                record_accumulator_persist_failure(ctx, "boundary");
                return;
            }
        };
        let seq = ctx.output.sequence_number() as i64;
        match handle
            .store()
            .save_boundary(handle.graph_name(), handle.accumulator_name(), bytes, seq)
            .await
        {
            Ok(_) => {
                metrics::counter!(
                    "cloacina_accumulator_checkpoint_writes_total",
                    "graph" => handle.graph_name().to_string(),
                    "accumulator" => handle.accumulator_name().to_string(),
                )
                .increment(1);
            }
            Err(e) => {
                tracing::warn!(name = %ctx.name, "boundary persistence failed: {}", e);
                record_accumulator_persist_failure(ctx, "boundary");
            }
        }
    }
}

// =============================================================================
// State Accumulator
// =============================================================================

/// A state accumulator holds a `VecDeque<T>` with a limit. It gets values
/// from the computation graph (a collector, or a write in the graph). It
/// stores the buffer on each write, and loads it at start. So the output of
/// the graph can come back as input to the next traversal.
///
/// The capacity modes:
/// - `capacity > 0`: a limit. At the capacity, it removes the oldest value.
/// - `capacity < 0` (for example, -1): no limit. The buffer grows.
/// - `capacity == 0`: a sink that only takes writes. It sends no history
///   back.
pub struct StateAccumulator<T: Serialize + DeserializeOwned + Send + Clone + 'static> {
    buffer: std::collections::VecDeque<T>,
    capacity: i32,
}

impl<T: Serialize + DeserializeOwned + Send + Clone + 'static> StateAccumulator<T> {
    /// Makes a state accumulator with an empty buffer and this capacity.
    pub fn new(capacity: i32) -> Self {
        Self {
            buffer: std::collections::VecDeque::new(),
            capacity,
        }
    }
}

/// Encodes a state window for the boundary wire.
///
/// The window has the SAME shape as passthrough events: `bincode(Vec<u8>)` of
/// JSON bytes (here, a JSON array). The encoding before, `bincode(Vec<T>)`,
/// did not decode for `serde_json::Value`, the type that the factory uses.
/// `Value` cannot deserialize from bincode, because bincode does not
/// describe itself (`deserialize_any`). So the fire log showed `null`, the
/// FFI cache conversion failed, and no consumer could read the window.
///
/// With one wire shape for each boundary, each decoder works.
fn state_window_frame<T: Serialize>(list: &[T]) -> Result<Vec<u8>, String> {
    serde_json::to_vec(list).map_err(|e| e.to_string())
}

/// Loads the stored buffer of a state accumulator into `acc`. Then it sends
/// the list to the reactor, so that the reactor has the state at start. The
/// function drops a buffer that does not decode, and logs it.
async fn restore_state_buffer<T: Serialize + DeserializeOwned + Send + Clone + 'static>(
    acc: &mut StateAccumulator<T>,
    ctx: &AccumulatorContext,
) {
    let Some(ref handle) = ctx.checkpoint else {
        return;
    };
    match handle
        .store()
        .load_state_buffer(handle.graph_name(), handle.accumulator_name())
        .await
    {
        Ok(Some((data, _cap))) => {
            if let Some(buffer) = decode_state_buffer::<T>(ctx, &data) {
                acc.buffer = buffer;
            }
        }
        Ok(None) => {
            tracing::debug!(name = %ctx.name, "no persisted state accumulator buffer found");
        }
        Err(e) => {
            tracing::warn!(name = %ctx.name, "failed to load state buffer: {}", e);
        }
    }

    send_initial_window(acc, ctx).await;
}

/// Decodes a stored state buffer. A buffer that decodes as neither JSON nor
/// bincode goes to the log, and gives `None`.
fn decode_state_buffer<T: DeserializeOwned>(
    ctx: &AccumulatorContext,
    data: &[u8],
) -> Option<std::collections::VecDeque<T>> {
    // JSON first (the current write format — see the save site for
    // why bincode cannot work here), then bincode for rows written
    // by older builds with a concrete T. A row that parses as
    // NEITHER is reported loudly: the silent `if let Ok` this
    // replaces is exactly how packaged windows vanished on
    // takeover without a single log line.
    match serde_json::from_slice::<std::collections::VecDeque<T>>(data)
        .ok()
        .or_else(|| types::deserialize::<std::collections::VecDeque<T>>(data).ok())
    {
        Some(buffer) => {
            tracing::info!(name = %ctx.name, entries = buffer.len(), "state accumulator restored from DAL");
            Some(buffer)
        }
        None => {
            tracing::warn!(
                name = %ctx.name,
                bytes = data.len(),
                "persisted state buffer could not be decoded as JSON or legacy \
                 bincode — the window is LOST and will restart empty"
            );
            None
        }
    }
}

/// Sends the restored list of a state accumulator to the reactor, so that
/// the reactor has the state at start. A failure goes to the log.
async fn send_initial_window<T: Serialize + DeserializeOwned + Send + Clone + 'static>(
    acc: &StateAccumulator<T>,
    ctx: &AccumulatorContext,
) {
    if !acc.buffer.is_empty() && acc.capacity != 0 {
        let list: Vec<T> = acc.buffer.iter().cloned().collect();
        match state_window_frame(&list) {
            Ok(frame) => {
                send_boundary(ctx, &frame).await;
            }
            Err(e) => {
                tracing::error!(name = %ctx.name, "state window encode failed: {}", e)
            }
        }
    }
}

/// Stores the buffer of a state accumulator, as JSON. It returns false when
/// the buffer does not serialize: then the caller takes the event as not
/// done, and sends no boundary. A failure of the store goes to the log.
async fn store_state_buffer<T: Serialize + DeserializeOwned + Send + Clone + 'static>(
    acc: &StateAccumulator<T>,
    ctx: &AccumulatorContext,
) -> bool {
    let Some(ref handle) = ctx.checkpoint else {
        return true;
    };
    // serde_json, NOT the bincode used elsewhere
    // (CLOACINA-T-0851): the packaged path instantiates
    // this runtime with T = serde_json::Value, and
    // bincode can SERIALIZE a Value but can never
    // DESERIALIZE one (Value requires deserialize_any,
    // which bincode does not support). Bincode here
    // meant packaged state windows were persisted in a
    // format that could not be read back — write-only
    // durability, found when a takeover restored an
    // empty window on a live cluster. JSON is
    // self-describing, so every T this runtime accepts
    // round-trips.
    let data = match serde_json::to_vec(&acc.buffer) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(name = %ctx.name, "state buffer serialization failed: {}", e);
            return false;
        }
    };
    if let Err(e) = handle
        .store()
        .save_state_buffer(
            handle.graph_name(),
            handle.accumulator_name(),
            data,
            acc.capacity,
        )
        .await
    {
        tracing::warn!(name = %ctx.name, "state buffer persistence failed: {}", e);
    }
    true
}

/// Sends the full list of a state accumulator as the boundary, and stores
/// the boundary when the send succeeds. A failure goes to the log. The next
/// start sends the stored list again, so the event counts in each case.
async fn emit_state_window<T: Serialize + DeserializeOwned + Send + Clone + 'static>(
    acc: &StateAccumulator<T>,
    ctx: &AccumulatorContext,
) {
    let list: Vec<T> = acc.buffer.iter().cloned().collect();
    match state_window_frame(&list) {
        Ok(frame) => {
            if let Sent::Delivered = send_boundary(ctx, &frame).await {
                persist_boundary(ctx, &list).await;
            }
        }
        Err(e) => {
            tracing::error!(name = %ctx.name, "state window encode failed: {}", e)
        }
    }
}

/// Adds `value` to the buffer of a state accumulator, and removes the oldest
/// over the capacity. Then it stores the buffer and sends the full list
/// (unless the accumulator is write-only). Gives false when the buffer does
/// not serialize: then the event stays open.
async fn take_state_value<T: Serialize + DeserializeOwned + Send + Clone + 'static>(
    acc: &mut StateAccumulator<T>,
    ctx: &AccumulatorContext,
    value: T,
) -> bool {
    acc.buffer.push_back(value);
    // Evict if over capacity (bounded mode)
    if acc.capacity > 0 {
        while acc.buffer.len() > acc.capacity as usize {
            acc.buffer.pop_front();
        }
    }
    set_accumulator_buffer_depth(ctx, acc.buffer.len() as f64);
    if !store_state_buffer(acc, ctx).await {
        return false;
    }
    // Emit full list as boundary (unless write-only mode)
    if acc.capacity != 0 {
        emit_state_window(acc, ctx).await;
    }
    true
}

/// Runs a state accumulator. It gets values on its socket and adds them to
/// its `VecDeque`. Over the capacity, it removes the oldest. It stores the
/// buffer and sends the full list as the boundary.
///
/// At start, it loads the buffer from the store and sends the current list to
/// the reactor.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) async fn state_accumulator_runtime<
    T: Serialize + DeserializeOwned + Send + Clone + 'static,
>(
    mut acc: StateAccumulator<T>,
    ctx: AccumulatorContext,
    socket_rx: mpsc::Receiver<Vec<u8>>,
) {
    set_health(&ctx, AccumulatorHealth::Starting);

    // Load from DAL on startup
    restore_state_buffer(&mut acc, &ctx).await;

    // CLOACINA-T-0744: state buffers were previously invisible to BOTH the
    // Prometheus gauge and the health API — report depth (incl. the restored
    // buffer) and the bounded capacity so the UI can render `N/capacity`.
    set_accumulator_buffer_depth(&ctx, acc.buffer.len() as f64);
    if acc.capacity > 0 {
        ctx.output.set_buffer_capacity(acc.capacity as u64);
    }

    set_health(&ctx, AccumulatorHealth::SocketOnly);

    let mut shutdown = ctx.shutdown.clone();
    let mut socket_rx = socket_rx;

    loop {
        tokio::select! {
            Some(bytes) = socket_rx.recv() => {
                if drops_oversized_event(&ctx, bytes.len(), "socket") {
                    socket_event_consumed(&ctx);
                    continue;
                }
                // Socket receives JSON from external sources
                match serde_json::from_slice::<T>(&bytes) {
                    Ok(value) => {
                        if !take_state_value(&mut acc, &ctx, value).await {
                            continue;
                        }
                    }
                    Err(e) => {
                        tracing::warn!(name = %ctx.name, "state accumulator deserialize error: {}", e);
                    }
                }
                socket_event_consumed(&ctx);
            }
            _ = shutdown.changed() => {
                tracing::debug!(name = %ctx.name, "state accumulator shutting down");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests;
