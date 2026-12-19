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

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, watch};

use crate::computation_graph::types::{self, SourceName};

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
    #[error("accumulator init failed: {0}")]
    Init(String),
    #[error("accumulator run failed: {0}")]
    Run(String),
    #[error("send failed: {0}")]
    Send(String),
    #[error("checkpoint error: {0}")]
    Checkpoint(String),
    /// CLOACINA-T-1327: the boundary is over the value limit, and the sender
    /// did not send it.
    #[error(
        "the value of {bytes} bytes is over the limit of {limit} bytes. Pass large data as a \
         pointer, or raise {}",
        crate::reactor::limits::VALUE_SETTING
    )]
    ValueTooLarge { bytes: usize, limit: u64 },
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
    /// The host stored the first `count` events that the source pushed. It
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
    pub fn new(sender: mpsc::Sender<(SourceName, Vec<u8>)>, source_name: SourceName) -> Self {
        Self {
            inner: sender,
            source_name,
            sequence: Arc::new(AtomicU64::new(0)),
            last_event_ms: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            buffer_depth: Arc::new(std::sync::atomic::AtomicI64::new(-1)),
            buffer_capacity: Arc::new(std::sync::atomic::AtomicI64::new(-1)),
            value_max_bytes: 0,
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
    pub async fn send<T: Serialize>(&self, boundary: &T) -> Result<(), AccumulatorError> {
        let bytes = types::serialize(boundary)
            .map_err(|e| AccumulatorError::Send(format!("serialization failed: {}", e)))?;
        if crate::reactor::limits::over(bytes.len(), self.value_max_bytes) {
            count_value_over_limit(self.source_name.as_str(), "emit");
            return Err(AccumulatorError::ValueTooLarge {
                bytes: bytes.len(),
                limit: self.value_max_bytes,
            });
        }
        self.inner
            .send((self.source_name.clone(), bytes))
            .await
            .map_err(|e| AccumulatorError::Send(format!("channel send failed: {}", e)))?;
        self.sequence.fetch_add(1, Ordering::SeqCst);
        // CLOACINA-T-0765: stamp last-emit for the freshness probe.
        self.last_event_ms.store(now_unix_ms(), Ordering::Relaxed);
        Ok(())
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
// Cognitive complexity 50 (limit 25): CLOACINA-T-1548 splits this function.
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

    // CLOACINA-T-1323: how the source learns what is stored, and how many of
    // its events were taken all the way.
    let source_ack = event_source.as_ref().and_then(|source| source.ack());
    let mut source_taken: u64 = 0;

    // Spawn event source task (or no-op wait if none provided)
    let name_loop = ctx.name.clone();
    let loop_handle = if let Some(source) = event_source {
        set_health(&ctx, AccumulatorHealth::Connecting);
        let shutdown_source = ctx.shutdown.clone();
        let event_tx_source = event_tx.clone();
        let name_source = name_loop.clone();
        let handle = tokio::spawn(async move {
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
        handle
    } else {
        set_health(&ctx, AccumulatorHealth::SocketOnly);
        let mut shutdown_loop = ctx.shutdown.clone();
        tokio::spawn(async move {
            let _ = shutdown_loop.changed().await;
            tracing::debug!(name = %name_loop, "event loop task shutting down");
        })
    };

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
            _ = shutdown_proc.changed() => {
                tracing::debug!(name = %ctx.name, "processor task shutting down");
                break;
            }
        };
        // CLOACINA-T-1327: an event over the value limit is dropped. It still
        // counts as taken, so the acks of the events after it go on.
        let at = if from_socket { "socket" } else { "source" };
        if !drops_oversized_event(&ctx, event.len(), at) {
            let emit_started = std::time::Instant::now();
            if let Some(boundary) = acc.process(event) {
                if let Err(e) = ctx.output.send(&boundary).await {
                    tracing::error!(name = %ctx.name, "boundary send failed: {}", e);
                } else {
                    persist_boundary(&ctx, &boundary).await;
                }
            }
            if let Err(e) = acc.save_state(&ctx).await {
                tracing::warn!(name = %ctx.name, "accumulator state save failed: {}", e);
                record_accumulator_persist_failure(&ctx, "checkpoint");
            }
            record_accumulator_event(&ctx, kind, emit_started);
        }
        if from_socket {
            socket_event_consumed(&ctx);
        } else if let Some(ack) = &source_ack {
            source_taken += 1;
            source_event_consumed(&ctx, source_taken, ack);
        }
    }

    // Wait for spawned tasks to finish
    let _ = loop_handle.await;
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

/// Runs a polling accumulator as a loop on a timer.
///
/// On each tick, it calls `poll()`. On `Some`, it serializes and sends the
/// boundary. It also takes socket events, as a passthrough does, so external
/// pushes still work.
// Cognitive complexity 90 (limit 25): CLOACINA-T-1548 splits this function.
#[allow(clippy::cognitive_complexity)]
pub async fn polling_accumulator_runtime<P: PollingAccumulator>(
    mut poller: P,
    ctx: AccumulatorContext,
    socket_rx: mpsc::Receiver<Vec<u8>>,
) {
    set_health(&ctx, AccumulatorHealth::Starting);
    // Polling accumulators don't buffer — emit a stable 0 series for dashboards.
    set_accumulator_buffer_depth(&ctx, 0.0);

    // Restore last poll output from checkpoint and emit to reactor
    if let Some(ref handle) = ctx.checkpoint {
        match handle.load::<P::Output>().await {
            Ok(Some(output)) => {
                tracing::info!(name = %ctx.name, "polling accumulator restored last output from checkpoint");
                if let Err(e) = ctx.output.send(&output).await {
                    tracing::warn!(name = %ctx.name, "failed to emit restored poll output: {}", e);
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(name = %ctx.name, "failed to load polling checkpoint: {}", e);
            }
        }
    }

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
                let emit_started = std::time::Instant::now();
                // A poll still out at shutdown is dropped: its value would
                // have no reactor to go to.
                let polled = tokio::select! {
                    polled = poller.poll() => polled,
                    _ = shutdown.changed() => {
                        tracing::debug!(name = %ctx.name, "polling accumulator shutting down during a poll");
                        break;
                    }
                };
                if let Some(output) = polled {
                    if let Err(e) = ctx.output.send(&output).await {
                        tracing::error!(name = %ctx.name, "polling boundary send failed: {}", e);
                    } else {
                        persist_boundary(&ctx, &output).await;
                        // Checkpoint the last successful poll output
                        if let Some(ref handle) = ctx.checkpoint
                            && let Err(e) = handle.save(&output).await {
                                tracing::warn!(name = %ctx.name, "polling checkpoint save failed: {}", e);
                                record_accumulator_persist_failure(&ctx, "checkpoint");
                            }
                    }
                    record_accumulator_event(&ctx, "polling", emit_started);
                }
            }
            Some(bytes) = socket_rx.recv() => {
                if drops_oversized_event(&ctx, bytes.len(), "socket") {
                    socket_event_consumed(&ctx);
                    continue;
                }
                let emit_started = std::time::Instant::now();
                // Socket receives JSON from external sources
                match serde_json::from_slice::<P::Output>(&bytes) {
                    Ok(output) => {
                        if let Err(e) = ctx.output.send(&output).await {
                            tracing::error!(name = %ctx.name, "socket boundary send failed: {}", e);
                        } else {
                            persist_boundary(&ctx, &output).await;
                        }
                    }
                    Err(e) => {
                        tracing::warn!(name = %ctx.name, "socket deserialize error: {}", e);
                    }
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
/// - Shutdown, which drains the rest of the buffer.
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
// Cognitive complexity 43 (limit 25): CLOACINA-T-1548 splits this function.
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

    // Restore buffered events from checkpoint if available
    let mut buffer: Vec<Vec<u8>> = Vec::new();
    if let Some(ref handle) = ctx.checkpoint {
        match handle.load::<Vec<Vec<u8>>>().await {
            Ok(Some(raw_events)) => {
                buffer = raw_events;
                if !buffer.is_empty() {
                    tracing::info!(name = %ctx.name, events = buffer.len(), "batch buffer restored from checkpoint");
                    set_accumulator_buffer_depth(&ctx, buffer.len() as f64);
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(name = %ctx.name, "failed to load batch checkpoint: {}", e);
            }
        }
    }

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
                buffer.push(bytes);
                set_accumulator_buffer_depth(&ctx, buffer.len() as f64);
                // Persist buffer snapshot for crash resilience
                persist_batch_buffer(&ctx, &buffer).await;
                // Check size threshold
                if let Some(max) = config.max_buffer_size
                    && buffer.len() >= max {
                        flush_batch(&mut acc, &mut buffer, &ctx).await;
                        set_accumulator_buffer_depth(&ctx, 0.0);
                    }
                socket_event_consumed(&ctx);
            }
            Some(()) = flush_rx.recv() => {
                flush_batch(&mut acc, &mut buffer, &ctx).await;
                set_accumulator_buffer_depth(&ctx, 0.0);
                // Clear checkpoint after flush (buffer is empty)
                persist_batch_buffer(&ctx, &[]).await;
            }
            _ = async {
                match timer.as_mut() {
                    Some(t) => t.tick().await,
                    None => std::future::pending().await,
                }
            } => {
                flush_batch(&mut acc, &mut buffer, &ctx).await;
                set_accumulator_buffer_depth(&ctx, 0.0);
            }
            _ = shutdown.changed() => {
                tracing::debug!(name = %ctx.name, "batch accumulator shutting down, draining buffer");
                // Drain remaining buffer on shutdown
                flush_batch(&mut acc, &mut buffer, &ctx).await;
                set_accumulator_buffer_depth(&ctx, 0.0);
                break;
            }
        }
    }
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

/// Tells the store of the accumulator that the accumulator took `taken`
/// events of its stream source all the way (CLOACINA-T-1323). With no store,
/// nothing keeps the count, so the function tells the source at once.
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

/// Stores a snapshot of the batch buffer, so that the buffer survives a
/// crash. A failure goes to the log and a counter.
async fn persist_batch_buffer(ctx: &AccumulatorContext, buffer: &[Vec<u8>]) {
    if let Some(ref handle) = ctx.checkpoint
        && let Err(e) = handle.save(&buffer.to_vec()).await
    {
        tracing::warn!(name = %ctx.name, "batch buffer checkpoint failed: {}", e);
        record_accumulator_persist_failure(ctx, "batch_buffer");
    }
}

/// Flushes the buffer through the batch accumulator, and sends the boundary
/// that it makes, if any.
async fn flush_batch<B: BatchAccumulator>(
    acc: &mut B,
    buffer: &mut Vec<Vec<u8>>,
    ctx: &AccumulatorContext,
) {
    if buffer.is_empty() {
        return;
    }
    let emit_started = std::time::Instant::now();
    let batch = std::mem::take(buffer);
    let count = batch.len();
    if let Some(output) = acc.process_batch(batch) {
        if let Err(e) = ctx.output.send(&output).await {
            tracing::error!(name = %ctx.name, "batch boundary send failed: {}", e);
        } else {
            tracing::debug!(name = %ctx.name, events = count, "batch flushed");
            persist_boundary(ctx, &output).await;
        }
    }
    // One emit_total + emit_duration per flush — operators see flush rate
    // and per-flush latency, while `cloacina_accumulator_buffer_depth` shows
    // the size that drove the flush.
    record_accumulator_event(ctx, "batch", emit_started);
}

// =============================================================================
// Internal helpers
// =============================================================================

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

/// Runs a state accumulator. It gets values on its socket and adds them to
/// its `VecDeque`. Over the capacity, it removes the oldest. It stores the
/// buffer and sends the full list as the boundary.
///
/// At start, it loads the buffer from the store and sends the current list to
/// the reactor.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
// Cognitive complexity 111 (limit 25): CLOACINA-T-1548 splits this function.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn state_accumulator_runtime<
    T: Serialize + DeserializeOwned + Send + Clone + 'static,
>(
    mut acc: StateAccumulator<T>,
    ctx: AccumulatorContext,
    socket_rx: mpsc::Receiver<Vec<u8>>,
) {
    set_health(&ctx, AccumulatorHealth::Starting);

    // Load from DAL on startup
    if let Some(ref handle) = ctx.checkpoint {
        match handle
            .store()
            .load_state_buffer(handle.graph_name(), handle.accumulator_name())
            .await
        {
            Ok(Some((data, _cap))) => {
                // JSON first (the current write format — see the save site for
                // why bincode cannot work here), then bincode for rows written
                // by older builds with a concrete T. A row that parses as
                // NEITHER is reported loudly: the silent `if let Ok` this
                // replaces is exactly how packaged windows vanished on
                // takeover without a single log line.
                match serde_json::from_slice::<std::collections::VecDeque<T>>(&data)
                    .ok()
                    .or_else(|| types::deserialize::<std::collections::VecDeque<T>>(&data).ok())
                {
                    Some(buffer) => {
                        acc.buffer = buffer;
                        tracing::info!(name = %ctx.name, entries = acc.buffer.len(), "state accumulator restored from DAL");
                    }
                    None => {
                        tracing::warn!(
                            name = %ctx.name,
                            bytes = data.len(),
                            "persisted state buffer could not be decoded as JSON or legacy \
                             bincode — the window is LOST and will restart empty"
                        );
                    }
                }
            }
            Ok(None) => {
                tracing::debug!(name = %ctx.name, "no persisted state accumulator buffer found");
            }
            Err(e) => {
                tracing::warn!(name = %ctx.name, "failed to load state buffer: {}", e);
            }
        }

        // Emit current list to reactor immediately (so reactor has state on startup)
        if !acc.buffer.is_empty() && acc.capacity != 0 {
            let list: Vec<T> = acc.buffer.iter().cloned().collect();
            match state_window_frame(&list) {
                Ok(frame) => {
                    if let Err(e) = ctx.output.send(&frame).await {
                        tracing::error!(name = %ctx.name, "state accumulator initial emit failed: {}", e);
                    }
                }
                Err(e) => {
                    tracing::error!(name = %ctx.name, "state window encode failed: {}", e)
                }
            }
        }
    }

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
                        // Append to buffer
                        acc.buffer.push_back(value);

                        // Evict if over capacity (bounded mode)
                        if acc.capacity > 0 {
                            while acc.buffer.len() > acc.capacity as usize {
                                acc.buffer.pop_front();
                            }
                        }
                        set_accumulator_buffer_depth(&ctx, acc.buffer.len() as f64);

                        // Persist to DAL
                        if let Some(ref handle) = ctx.checkpoint {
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
                                    continue;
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
                        }

                        // Emit full list as boundary (unless write-only mode)
                        if acc.capacity != 0 {
                            let list: Vec<T> = acc.buffer.iter().cloned().collect();
                            match state_window_frame(&list) {
                                Ok(frame) => {
                                    if let Err(e) = ctx.output.send(&frame).await {
                                        tracing::error!(name = %ctx.name, "state accumulator emit failed: {}", e);
                                    } else {
                                        persist_boundary(&ctx, &list).await;
                                    }
                                }
                                Err(e) => {
                                    tracing::error!(name = %ctx.name, "state window encode failed: {}", e)
                                }
                            }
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
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    struct TestEvent {
        value: f64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    struct TestBoundary {
        result: f64,
    }

    struct DoubleAccumulator;

    #[async_trait::async_trait]
    impl Accumulator for DoubleAccumulator {
        type Output = TestBoundary;

        fn process(&mut self, event: Vec<u8>) -> Option<TestBoundary> {
            let parsed: TestEvent = serde_json::from_slice(&event).ok()?;
            Some(TestBoundary {
                result: parsed.value * 2.0,
            })
        }
    }

    #[tokio::test]
    async fn test_boundary_sender_round_trip() {
        let (tx, mut rx) = mpsc::channel(10);
        let sender = BoundarySender::new(tx, SourceName::new("test"));

        let boundary = TestBoundary { result: 42.0 };
        sender.send(&boundary).await.unwrap();

        let (name, bytes) = rx.recv().await.unwrap();
        assert_eq!(name, SourceName::new("test"));

        let decoded: TestBoundary = types::deserialize(&bytes).unwrap();
        assert_eq!(decoded, boundary);
    }

    // CLOACINA-T-0715: a stream/event-source accumulator must advance to Live so
    // the reactor's startup health-gate clears. It previously stuck at
    // Connecting, gating Kafka-fed reactors forever (they received messages but
    // never fired).
    #[tokio::test]
    async fn test_stream_accumulator_reaches_live() {
        struct IdleSource;
        #[async_trait::async_trait]
        impl EventSource for IdleSource {
            async fn run(
                self,
                _events: mpsc::Sender<Vec<u8>>,
                mut shutdown: watch::Receiver<bool>,
            ) -> Result<(), AccumulatorError> {
                let _ = shutdown.changed().await;
                Ok(())
            }
        }

        let (boundary_tx, _boundary_rx) = mpsc::channel(10);
        let (_socket_tx, socket_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();
        let (health_tx, health_rx) = health_channel();

        let ctx = AccumulatorContext {
            output: BoundarySender::new(boundary_tx, SourceName::new("stream_acc")),
            name: "stream_acc".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: Some(health_tx),
        };

        let handle = tokio::spawn(accumulator_runtime_with_source(
            DoubleAccumulator,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
            IdleSource,
        ));

        // Health must reach Live (not stay Connecting) shortly after start.
        let mut ok = false;
        for _ in 0..50 {
            if matches!(*health_rx.borrow(), AccumulatorHealth::Live) {
                ok = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            ok,
            "stream accumulator should reach Live; was {:?}",
            *health_rx.borrow()
        );

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    #[tokio::test]
    async fn test_accumulator_runtime_processes_socket_events() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (socket_tx, socket_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("test_acc"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "test_acc".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let acc = DoubleAccumulator;

        // Spawn the runtime
        let handle = tokio::spawn(accumulator_runtime(
            acc,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));

        // Push an event via socket
        let event = TestEvent { value: 5.0 };
        let event_bytes = serde_json::to_vec(&event).unwrap();
        socket_tx.send(event_bytes).await.unwrap();

        // Read the boundary
        let (name, bytes) = boundary_rx.recv().await.unwrap();
        assert_eq!(name, SourceName::new("test_acc"));
        let boundary: TestBoundary = types::deserialize(&bytes).unwrap();
        assert_eq!(boundary.result, 10.0);

        // Shutdown
        shutdown_tx.send(true).unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn test_accumulator_runtime_multiple_events() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (socket_tx, socket_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("multi"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "multi".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let handle = tokio::spawn(accumulator_runtime(
            DoubleAccumulator,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));

        // Push 3 events
        for v in [1.0, 2.0, 3.0] {
            let bytes = serde_json::to_vec(&TestEvent { value: v }).unwrap();
            socket_tx.send(bytes).await.unwrap();
        }

        // Read 3 boundaries in order
        for expected in [2.0, 4.0, 6.0] {
            let (_, bytes) = boundary_rx.recv().await.unwrap();
            let boundary: TestBoundary = types::deserialize(&bytes).unwrap();
            assert_eq!(boundary.result, expected);
        }

        shutdown_tx.send(true).unwrap();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn test_accumulator_shutdown() {
        let (boundary_tx, _boundary_rx) = mpsc::channel(10);
        let (_socket_tx, socket_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("shutdown_test"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "shutdown_test".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let handle = tokio::spawn(accumulator_runtime(
            DoubleAccumulator,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));

        // Shutdown immediately
        shutdown_tx.send(true).unwrap();

        // Should complete without hanging
        tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("runtime should shut down within 2 seconds")
            .unwrap();
    }

    // --- Polling accumulator tests ---

    struct CountingPoller {
        count: u32,
        max: u32,
    }

    #[async_trait::async_trait]
    impl PollingAccumulator for CountingPoller {
        type Output = TestBoundary;

        async fn poll(&mut self) -> Option<TestBoundary> {
            self.count += 1;
            if self.count <= self.max {
                Some(TestBoundary {
                    result: self.count as f64,
                })
            } else {
                None // "no change" after max polls
            }
        }

        fn interval(&self) -> std::time::Duration {
            std::time::Duration::from_millis(50)
        }
    }

    #[tokio::test]
    async fn test_polling_accumulator_emits_on_some() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (_socket_tx, socket_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("poller"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "poller".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let poller = CountingPoller { count: 0, max: 3 };
        let handle = tokio::spawn(polling_accumulator_runtime(poller, ctx, socket_rx));

        // Wait for 3 polls (50ms each + first tick skipped = ~200ms)
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;

        // Should have received 3 boundaries
        let mut received = vec![];
        while let Ok((_name, bytes)) = boundary_rx.try_recv() {
            let b: TestBoundary = types::deserialize(&bytes).unwrap();
            received.push(b.result);
        }
        assert!(
            received.len() >= 3,
            "expected at least 3 polls, got {}",
            received.len()
        );
        assert_eq!(received[0], 1.0);
        assert_eq!(received[1], 2.0);
        assert_eq!(received[2], 3.0);

        shutdown_tx.send(true).unwrap();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn test_polling_accumulator_skips_on_none() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (_socket_tx, socket_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("skip_poller"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "skip_poller".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        // max=0 means poll always returns None
        let poller = CountingPoller { count: 0, max: 0 };
        let handle = tokio::spawn(polling_accumulator_runtime(poller, ctx, socket_rx));

        // Wait for a few poll cycles
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Should have received zero boundaries
        assert!(
            boundary_rx.try_recv().is_err(),
            "should not have received any boundary"
        );

        shutdown_tx.send(true).unwrap();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn test_polling_accumulator_shutdown() {
        let (boundary_tx, _boundary_rx) = mpsc::channel(10);
        let (_socket_tx, socket_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("shutdown_poller"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "shutdown_poller".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let poller = CountingPoller { count: 0, max: 100 };
        let handle = tokio::spawn(polling_accumulator_runtime(poller, ctx, socket_rx));

        // Shutdown immediately
        shutdown_tx.send(true).unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("polling runtime should shut down within 2 seconds")
            .unwrap();
    }

    // --- Batch accumulator tests ---

    struct SumBatchAccumulator;

    #[async_trait::async_trait]
    impl BatchAccumulator for SumBatchAccumulator {
        type Output = TestBoundary;

        fn process_batch(&mut self, events: Vec<Vec<u8>>) -> Option<TestBoundary> {
            let sum: f64 = events
                .iter()
                .filter_map(|raw| serde_json::from_slice::<TestEvent>(raw).ok())
                .map(|e| e.value)
                .sum();
            Some(TestBoundary { result: sum })
        }
    }

    #[tokio::test]
    async fn test_batch_accumulator_flush_on_signal() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (socket_tx, socket_rx) = mpsc::channel(10);
        let (flush_tx, flush_rx) = flush_signal();
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("batch_signal"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "batch_signal".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let config = BatchAccumulatorConfig::default(); // no timer, no size threshold

        let handle = tokio::spawn(batch_accumulator_runtime(
            SumBatchAccumulator,
            ctx,
            socket_rx,
            flush_rx,
            config,
        ));

        // Push 3 events
        for v in [10.0, 20.0, 30.0] {
            socket_tx
                .send(serde_json::to_vec(&TestEvent { value: v }).unwrap())
                .await
                .unwrap();
        }

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // No boundary yet — no flush signal sent
        assert!(boundary_rx.try_recv().is_err());

        // Send flush signal
        flush_tx.send(()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Should get one boundary with sum = 60.0
        let (_name, bytes) = boundary_rx.recv().await.unwrap();
        let b: TestBoundary = types::deserialize(&bytes).unwrap();
        assert_eq!(b.result, 60.0);

        shutdown_tx.send(true).unwrap();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn test_batch_accumulator_flush_on_timer() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (socket_tx, socket_rx) = mpsc::channel(10);
        let (_flush_tx, flush_rx) = flush_signal();
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("batch"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "batch".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let config = BatchAccumulatorConfig {
            flush_interval: Some(std::time::Duration::from_millis(100)),
            max_buffer_size: None,
        };

        let handle = tokio::spawn(batch_accumulator_runtime(
            SumBatchAccumulator,
            ctx,
            socket_rx,
            flush_rx,
            config,
        ));

        // Push 5 events quickly (before timer fires)
        for v in [1.0, 2.0, 3.0, 4.0, 5.0] {
            socket_tx
                .send(serde_json::to_vec(&TestEvent { value: v }).unwrap())
                .await
                .unwrap();
        }

        // Wait for timer flush
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Should get ONE boundary with sum = 15.0
        let (_name, bytes) = boundary_rx.recv().await.unwrap();
        let b: TestBoundary = types::deserialize(&bytes).unwrap();
        assert_eq!(b.result, 15.0);

        shutdown_tx.send(true).unwrap();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn test_batch_accumulator_empty_flush_skips() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (_socket_tx, socket_rx) = mpsc::channel(10);
        let (flush_tx, flush_rx) = flush_signal();
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("empty_batch"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "empty_batch".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let config = BatchAccumulatorConfig::default();

        let handle = tokio::spawn(batch_accumulator_runtime(
            SumBatchAccumulator,
            ctx,
            socket_rx,
            flush_rx,
            config,
        ));

        // Send flush with empty buffer
        flush_tx.send(()).await.unwrap();

        // Wait for a few flush cycles with no events
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Should have no boundaries
        assert!(boundary_rx.try_recv().is_err());

        shutdown_tx.send(true).unwrap();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn test_batch_accumulator_max_buffer_size() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (socket_tx, socket_rx) = mpsc::channel(10);
        let (_flush_tx, flush_rx) = flush_signal();
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("size_batch"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "size_batch".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let config = BatchAccumulatorConfig {
            flush_interval: None,     // no timer
            max_buffer_size: Some(3), // flush at 3 events
        };

        let handle = tokio::spawn(batch_accumulator_runtime(
            SumBatchAccumulator,
            ctx,
            socket_rx,
            flush_rx,
            config,
        ));

        // Push exactly 3 events — should trigger size-based flush
        for v in [10.0, 20.0, 30.0] {
            socket_tx
                .send(serde_json::to_vec(&TestEvent { value: v }).unwrap())
                .await
                .unwrap();
        }

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Should get boundary with sum = 60.0
        let (_name, bytes) = boundary_rx.recv().await.unwrap();
        let b: TestBoundary = types::deserialize(&bytes).unwrap();
        assert_eq!(b.result, 60.0);

        shutdown_tx.send(true).unwrap();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn test_batch_accumulator_shutdown_drains() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (socket_tx, socket_rx) = mpsc::channel(10);
        let (_flush_tx, flush_rx) = flush_signal();
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("drain_batch"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "drain_batch".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let config = BatchAccumulatorConfig::default(); // no timer, no size

        let handle = tokio::spawn(batch_accumulator_runtime(
            SumBatchAccumulator,
            ctx,
            socket_rx,
            flush_rx,
            config,
        ));

        // Push events without triggering flush
        for v in [1.0, 2.0] {
            socket_tx
                .send(serde_json::to_vec(&TestEvent { value: v }).unwrap())
                .await
                .unwrap();
        }

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Shutdown — should drain remaining buffer
        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;

        // Should get one boundary from the drain
        let (_name, bytes) = boundary_rx.recv().await.unwrap();
        let b: TestBoundary = types::deserialize(&bytes).unwrap();
        assert_eq!(b.result, 3.0); // 1.0 + 2.0
    }

    struct FilterAccumulator;

    #[async_trait::async_trait]
    impl Accumulator for FilterAccumulator {
        type Output = TestBoundary;

        fn process(&mut self, event: Vec<u8>) -> Option<TestBoundary> {
            let parsed: TestEvent = serde_json::from_slice(&event).ok()?;
            // Only produce boundary for values > 5
            if parsed.value > 5.0 {
                Some(TestBoundary {
                    result: parsed.value,
                })
            } else {
                None
            }
        }
    }

    #[tokio::test]
    async fn test_accumulator_process_returns_none() {
        let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
        let (socket_tx, socket_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let sender = BoundarySender::new(boundary_tx, SourceName::new("filter"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "filter".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };

        let handle = tokio::spawn(accumulator_runtime(
            FilterAccumulator,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));

        // Push event below threshold (should produce no boundary)
        socket_tx
            .send(serde_json::to_vec(&TestEvent { value: 3.0 }).unwrap())
            .await
            .unwrap();

        // Push event above threshold (should produce boundary)
        socket_tx
            .send(serde_json::to_vec(&TestEvent { value: 10.0 }).unwrap())
            .await
            .unwrap();

        // Only one boundary should come through
        let (_, bytes) = boundary_rx.recv().await.unwrap();
        let boundary: TestBoundary = types::deserialize(&bytes).unwrap();
        assert_eq!(boundary.result, 10.0);

        shutdown_tx.send(true).unwrap();
        handle.await.unwrap();
    }

    // --- State accumulator runtime tests (CLOACINA-T-0688) ---
    //
    // These exercise the RUNTIME wiring that `@cloaca.state_accumulator(capacity=N)`
    // (and `StateAccumulatorFactory`) drive: values pushed over the socket are
    // appended to a bounded `VecDeque`, oldest entries are evicted past capacity,
    // and the full bounded history is emitted back as the boundary on every write.
    // The boundary wire-type is `Vec<T>` (see `state_accumulator_runtime`), so we
    // decode boundaries as `Vec<serde_json::Value>` to mirror the
    // `serde_json::Value` instantiation used by `StateAccumulatorFactory`.

    /// The context, the boundary receiver and the shutdown sender.
    type StateCtx = (
        AccumulatorContext,
        mpsc::Receiver<(SourceName, Vec<u8>)>,
        watch::Sender<bool>,
    );

    /// Builds a small `AccumulatorContext` fed by its socket, with no store and
    /// no health, as the other runtime tests do.
    fn make_state_ctx(name: &str) -> StateCtx {
        let (boundary_tx, boundary_rx) = mpsc::channel(32);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();
        let ctx = AccumulatorContext {
            output: BoundarySender::new(boundary_tx, SourceName::new(name)),
            name: name.to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };
        (ctx, boundary_rx, shutdown_tx)
    }

    /// Runs `state_accumulator_runtime::<serde_json::Value>` over the socket.
    /// With a capacity limit, it removes the oldest entries, and each boundary
    /// is the kept history (the newest `capacity` values).
    #[tokio::test]
    async fn test_state_accumulator_runtime_bounded_evicts_and_emits_history() {
        let capacity = 2;
        let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(32);
        let (ctx, mut boundary_rx, shutdown_tx) = make_state_ctx("state_bounded");
        let acc = StateAccumulator::<serde_json::Value>::new(capacity);
        let handle = tokio::spawn(state_accumulator_runtime(acc, ctx, socket_rx));

        // Feed 3 values (> capacity 2): 1, 2, 3.
        for v in [1_i64, 2, 3] {
            socket_tx
                .send(serde_json::to_vec(&serde_json::json!(v)).unwrap())
                .await
                .unwrap();
        }

        // Expect 3 boundaries, each the bounded history after that write:
        //   after 1 -> [1]
        //   after 2 -> [1, 2]
        //   after 3 -> [2, 3]   (oldest "1" evicted)
        let expected: Vec<Vec<i64>> = vec![vec![1], vec![1, 2], vec![2, 3]];
        for exp in expected {
            let (name, bytes) =
                tokio::time::timeout(std::time::Duration::from_secs(2), boundary_rx.recv())
                    .await
                    .expect("boundary should arrive within 2s")
                    .expect("boundary channel open");
            assert_eq!(name, SourceName::new("state_bounded"));
            // CLOACINA-T-0842: the window ships as JSON-array bytes in the
            // passthrough bincode(Vec<u8>) wrapper (one wire shape for every
            // boundary) — decode accordingly.
            let json_bytes: Vec<u8> = types::deserialize(&bytes).unwrap();
            let list: Vec<i64> = serde_json::from_slice(&json_bytes).unwrap();
            assert_eq!(
                list, exp,
                "bounded history mismatch (capacity={})",
                capacity
            );
        }

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// The freshness probe reports the live depth and the capacity of the
    /// state buffer, so the health API can show `N/capacity`.
    #[tokio::test]
    async fn test_state_accumulator_probe_reports_buffer_fill() {
        let capacity = 5;
        let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(32);
        let (boundary_tx, mut boundary_rx) = mpsc::channel(32);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();
        let probe = FreshnessHandle::new();
        let ctx = AccumulatorContext {
            output: BoundarySender::with_freshness(
                boundary_tx,
                SourceName::new("state_probe"),
                probe.clone(),
            ),
            name: "state_probe".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };
        let acc = StateAccumulator::<serde_json::Value>::new(capacity);
        let handle = tokio::spawn(state_accumulator_runtime(acc, ctx, socket_rx));

        for v in [1_i64, 2, 3] {
            socket_tx
                .send(serde_json::to_vec(&serde_json::json!(v)).unwrap())
                .await
                .unwrap();
            // Consume the emitted boundary so the ingest completed.
            tokio::time::timeout(std::time::Duration::from_secs(2), boundary_rx.recv())
                .await
                .expect("boundary should arrive within 2s")
                .expect("boundary channel open");
        }

        assert_eq!(probe.buffer_depth(), Some(3), "3 ingests -> depth 3");
        assert_eq!(
            probe.buffer_capacity(),
            Some(5),
            "bounded capacity reported"
        );
        assert_eq!(probe.events_total(), 3);

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// `capacity == 0` is a sink that only takes writes. The buffer keeps the
    /// values, but the runtime sends NO boundary back to the reactor.
    #[tokio::test]
    async fn test_state_accumulator_runtime_write_only_emits_nothing() {
        let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(32);
        let (ctx, mut boundary_rx, shutdown_tx) = make_state_ctx("state_write_only");
        let acc = StateAccumulator::<serde_json::Value>::new(0);
        let handle = tokio::spawn(state_accumulator_runtime(acc, ctx, socket_rx));

        for v in [10_i64, 20, 30] {
            socket_tx
                .send(serde_json::to_vec(&serde_json::json!(v)).unwrap())
                .await
                .unwrap();
        }

        // Give the runtime time to process; assert no boundary was emitted.
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert!(
            boundary_rx.try_recv().is_err(),
            "write-only (capacity==0) state accumulator must not emit a boundary"
        );

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// The packaged state path runs with T = serde_json::Value. Bincode can
    /// serialize a Value, but can NEVER deserialize one (it does not support
    /// deserialize_any). This test holds the failure that made packaged
    /// windows unreadable. If bincode starts to pass, look again at the order
    /// of the fallback in the restore path.
    #[test]
    fn bincode_cannot_round_trip_a_value_window() {
        use std::collections::VecDeque;
        let window: VecDeque<serde_json::Value> =
            vec![serde_json::json!(11), serde_json::json!(22)].into();
        let bytes = types::serialize(&window).expect("serializing succeeds — that is the trap");
        assert!(
            types::deserialize::<VecDeque<serde_json::Value>>(&bytes).is_err(),
            "bincode deserialized a serde_json::Value — the JSON buffer format \
             and its legacy fallback should be revisited"
        );
    }

    /// The fix: JSON gives back each T that the runtime takes, also Value.
    #[test]
    fn json_round_trips_both_value_and_typed_windows() {
        use std::collections::VecDeque;
        let vals: VecDeque<serde_json::Value> =
            vec![serde_json::json!({"p": 1.5}), serde_json::json!(7)].into();
        let bytes = serde_json::to_vec(&vals).unwrap();
        let back: VecDeque<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(vals, back);

        let nums: VecDeque<u64> = vec![11, 22, 33].into();
        let bytes = serde_json::to_vec(&nums).unwrap();
        let back: VecDeque<u64> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(nums, back);
    }

    /// Old rows: a bincode row that an older build wrote with a CONCRETE T
    /// must still restore through the fallback arm.
    #[test]
    fn legacy_bincode_typed_rows_still_decode_via_the_fallback() {
        use std::collections::VecDeque;
        let nums: VecDeque<u64> = vec![1, 2, 3].into();
        let legacy = types::serialize(&nums).unwrap();
        // Mirrors the restore path's ordering: JSON first, bincode second.
        let restored = serde_json::from_slice::<VecDeque<u64>>(&legacy)
            .ok()
            .or_else(|| types::deserialize::<VecDeque<u64>>(&legacy).ok())
            .expect("legacy typed row must decode via the bincode fallback");
        assert_eq!(restored, nums);
    }

    /// An accumulator whose boundary is the event's bytes, `grow` times.
    struct Repeat {
        grow: usize,
    }

    #[async_trait::async_trait]
    impl Accumulator for Repeat {
        type Output = Vec<u8>;
        fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
            Some(event.repeat(self.grow))
        }
    }

    /// A source that pushes its events and then waits for the shutdown.
    struct GivenSource {
        events: Vec<Vec<u8>>,
        ack: Arc<dyn SourceAck>,
    }

    #[async_trait::async_trait]
    impl EventSource for GivenSource {
        async fn run(
            self,
            events: mpsc::Sender<Vec<u8>>,
            mut shutdown: watch::Receiver<bool>,
        ) -> Result<(), AccumulatorError> {
            for event in self.events {
                let _ = events.send(event).await;
            }
            let _ = shutdown.changed().await;
            Ok(())
        }

        fn ack(&self) -> Option<Arc<dyn SourceAck>> {
            Some(self.ack.clone())
        }
    }

    struct NoAck;
    impl SourceAck for NoAck {
        fn durable(&self, _count: u64) {}
    }

    /// The result of a run of the accumulator `acc` with a value limit of 64
    /// bytes. It holds the boundaries that the reactor got, and the socket
    /// events and source events that the store saw taken. It also holds the
    /// counts of `cloacina_accumulator_values_over_limit_total` by `at`.
    struct LimitedRun {
        boundaries: Vec<Vec<u8>>,
        socket_taken: u64,
        source_taken: u64,
        stored_boundary: bool,
        over_limit: std::collections::HashMap<String, u64>,
    }

    /// Runs `Repeat { grow }` with a value limit of 64 bytes and the store of
    /// a graph runner. It gets `socket` events on its socket and `source`
    /// events from a stream source, and runs until it has taken them all.
    fn run_limited(grow: usize, socket: Vec<Vec<u8>>, source: Vec<Vec<u8>>) -> LimitedRun {
        use crate::reactor::state_store::MemoryStateStore;
        let recorder = metrics_util::debugging::DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut run = metrics::with_local_recorder(&recorder, || {
            rt.block_on(async move {
                let store = MemoryStateStore::new();
                let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
                let (socket_tx, socket_rx) = mpsc::channel(10);
                let (shutdown_tx, shutdown_rx) = shutdown_signal();
                let ctx = AccumulatorContext {
                    output: BoundarySender::new(boundary_tx, SourceName::new("acc"))
                        .with_value_limit(64),
                    name: "acc".to_string(),
                    shutdown: shutdown_rx,
                    checkpoint: Some(CheckpointHandle::new(
                        store.clone(),
                        "rx".to_string(),
                        "acc".to_string(),
                    )),
                    health: None,
                };
                let (socket_count, source_count) = (socket.len() as u64, source.len() as u64);
                let handle = tokio::spawn(accumulator_runtime_with_source(
                    Repeat { grow },
                    ctx,
                    socket_rx,
                    AccumulatorRuntimeConfig::default(),
                    GivenSource {
                        events: source,
                        ack: Arc::new(NoAck),
                    },
                ));
                for event in socket {
                    socket_tx.send(event).await.unwrap();
                }
                let taken = |store: &MemoryStateStore| {
                    (
                        store.consumed().get("acc").copied().unwrap_or(0),
                        store.sources().first().map_or(0, |s| s.taken),
                    )
                };
                for _ in 0..200 {
                    if taken(&store) == (socket_count, source_count) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                shutdown_tx.send(true).unwrap();
                handle.await.unwrap();
                let mut boundaries = Vec::new();
                while let Ok((_, bytes)) = boundary_rx.try_recv() {
                    boundaries.push(types::deserialize::<Vec<u8>>(&bytes).unwrap());
                }
                let (socket_taken, source_taken) = taken(&store);
                LimitedRun {
                    boundaries,
                    socket_taken,
                    source_taken,
                    stored_boundary: store
                        .snapshot()
                        .1
                        .accumulators
                        .get("rx")
                        .and_then(|a| a.get("acc"))
                        .is_some_and(|a| a.boundary.is_some()),
                    over_limit: Default::default(),
                }
            })
        });
        for (key, _, _, value) in snapshotter.snapshot().into_vec() {
            if key.key().name() != "cloacina_accumulator_values_over_limit_total" {
                continue;
            }
            assert!(
                key.key()
                    .labels()
                    .any(|l| l.key() == "accumulator" && l.value() == "acc")
            );
            let at = key
                .key()
                .labels()
                .find(|l| l.key() == "at")
                .map(|l| l.value().to_string())
                .unwrap();
            if let metrics_util::debugging::DebugValue::Counter(n) = value {
                run.over_limit.insert(at, n);
            }
        }
        run
    }

    /// CLOACINA-T-1327: the runtime drops and counts a socket event over the
    /// value limit. The event still counts as taken, and the events after it
    /// go on.
    #[test]
    fn test_a_socket_event_over_the_value_limit_is_dropped_and_counted_as_taken() {
        // The boundary of the last event is 64 bytes: its 56 bytes and the 8
        // bytes of their length.
        let run = run_limited(1, vec![vec![1; 100], vec![2; 10], vec![3; 56]], Vec::new());
        assert_eq!(run.boundaries, vec![vec![2; 10], vec![3; 56]]);
        assert_eq!(run.socket_taken, 3);
        assert_eq!(run.over_limit, [("socket".to_string(), 1)].into());
    }

    /// CLOACINA-T-1327: the runtime drops and counts an event of a stream
    /// source over the value limit. The event still counts as taken, so the
    /// acks of the source go on, and the stream goes on.
    #[test]
    fn test_a_source_event_over_the_value_limit_is_dropped_and_counted_as_taken() {
        let run = run_limited(1, Vec::new(), vec![vec![1; 10], vec![2; 200], vec![3; 10]]);
        assert_eq!(run.boundaries, vec![vec![1; 10], vec![3; 10]]);
        assert_eq!(run.source_taken, 3);
        assert_eq!(run.over_limit, [("source".to_string(), 1)].into());
    }

    /// CLOACINA-T-1327: the runtime does not send a boundary over the value
    /// limit to the reactor, and does not store it. It counts the boundary,
    /// and its event counts as taken.
    #[test]
    fn test_a_boundary_over_the_value_limit_is_not_sent() {
        // An event of 10 bytes in, a boundary of 100 bytes out.
        let run = run_limited(10, vec![vec![1; 10]], Vec::new());
        assert!(run.boundaries.is_empty());
        assert!(!run.stored_boundary);
        assert_eq!(run.socket_taken, 1);
        assert_eq!(run.over_limit, [("emit".to_string(), 1)].into());
    }

    /// CLOACINA-T-1327: the sender names the size and the limit. A sender with
    /// no limit sends any size.
    #[tokio::test]
    async fn test_boundary_sender_refuses_a_value_over_its_limit() {
        let (tx, mut rx) = mpsc::channel(10);
        let limited = BoundarySender::new(tx.clone(), SourceName::new("acc")).with_value_limit(64);
        let error = limited.send(&vec![0u8; 100]).await.unwrap_err();
        assert!(
            matches!(error, AccumulatorError::ValueTooLarge { bytes, limit: 64 } if bytes > 100),
            "{error}"
        );
        assert_eq!(limited.sequence_number(), 0);
        assert!(rx.try_recv().is_err());

        let unlimited = BoundarySender::new(tx, SourceName::new("acc"));
        unlimited.send(&vec![0u8; 100_000]).await.unwrap();
        assert!(rx.try_recv().is_ok());
    }
}
