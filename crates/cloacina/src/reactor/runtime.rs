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

//! The reactor: the long-lived trigger that connects accumulators to a
//! compiled computation graph.
//!
//! It has three parts:
//! 1. **Receiver**: takes boundaries from the accumulators and updates the
//!    cache.
//! 2. **Strategy**: reads the reaction criteria to decide when to fire.
//! 3. **Executor**: calls the compiled graph function.
//!
//! CLOACINA-D-0005 is the full specification.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, mpsc, watch};

use crate::computation_graph::types::{GraphResult, InputCache, SourceName};
use crate::reactor::firing_payload::SourceFactories;
use crate::reactor::start_hold::StartHold;

/// The queue of the `sequential` strategy: a shared buffer of boundaries that
/// the executor drains in the order they came in. Each entry is
/// `(source, raw bytes)`.
type SeqQueue = Arc<RwLock<VecDeque<(SourceName, Vec<u8>)>>>;

/// The bytes of the values in the queue of a `sequential` reactor, against
/// its cap (CLOACINA-T-1327). At the cap, the receiver takes no boundary from
/// the accumulators until the executor takes one off the queue. So the
/// limited boundary channel fills and the accumulators wait. The reactor
/// drops no value.
struct QueueRoom {
    /// The most bytes of values in the queue. 0 means no cap.
    max_bytes: u64,
    bytes: std::sync::atomic::AtomicUsize,
    /// Gets a signal when a value leaves the queue.
    freed: tokio::sync::Notify,
}

impl QueueRoom {
    fn new(max_bytes: u64, bytes: usize) -> Self {
        Self {
            max_bytes,
            bytes: std::sync::atomic::AtomicUsize::new(bytes),
            freed: tokio::sync::Notify::new(),
        }
    }

    /// Whether a value of `value` bytes fits. An empty queue takes any
    /// value, so one value over the cap does not stop the reactor.
    fn fits(&self, value: usize) -> bool {
        let bytes = self.bytes.load(Ordering::SeqCst);
        self.max_bytes == 0 || bytes == 0 || (bytes + value) as u64 <= self.max_bytes
    }

    async fn push(&self, queue: &SeqQueue, source: SourceName, bytes: Vec<u8>) {
        self.bytes.fetch_add(bytes.len(), Ordering::SeqCst);
        queue.write().await.push_back((source, bytes));
    }

    async fn pop(&self, queue: &SeqQueue) {
        if let Some((_, bytes)) = queue.write().await.pop_front() {
            self.bytes.fetch_sub(bytes.len(), Ordering::SeqCst);
            self.freed.notify_one();
        }
    }
}

/// How often a reactor with a queue at its cap asks its executor to drain the
/// queue. A paused reactor drains on the next boundary after it resumes. At the
/// cap, the reactor takes no boundary that can give that signal.
const QUEUE_FULL_NUDGE: std::time::Duration = std::time::Duration::from_millis(250);

// =============================================================================
// Reactor Health
// =============================================================================

/// The health state of a reactor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum ReactorHealth {
    /// The reactor started and loads its state from the store.
    Starting,
    /// Some accumulators are healthy. The reactor waits for all of them.
    Warming {
        /// The names of the accumulators that are healthy.
        healthy: Vec<String>,
        /// The names of the accumulators that the reactor waits for.
        waiting: Vec<String>,
    },
    /// All accumulators are healthy, and the reactor reads its criteria.
    Live,
    /// The reactor was live, and an accumulator disconnected. The reactor
    /// runs on with old data. A reactor whose state writes failed many times
    /// in a row also shows this state, with `"persist"` in `disconnected`.
    Degraded {
        /// The names of the accumulators that disconnected, or `"persist"`.
        disconnected: Vec<String>,
    },
}

impl std::fmt::Display for ReactorHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Starting => write!(f, "starting"),
            Self::Warming { .. } => write!(f, "warming"),
            Self::Live => write!(f, "live"),
            Self::Degraded { .. } => write!(f, "degraded"),
        }
    }
}

impl ReactorHealth {
    /// Maps the `ReactorHealth` state onto the label values of the
    /// `cloacina_component_health` gauge (`starting | healthy | degraded`).
    /// `Warming` maps to `starting`.
    pub fn as_state_label(&self) -> &'static str {
        match self {
            Self::Starting | Self::Warming { .. } => "starting",
            Self::Live => "healthy",
            Self::Degraded { .. } => "degraded",
        }
    }
}

/// Makes the channel on which a reactor reports its health.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn reactor_health_channel()
-> (watch::Sender<ReactorHealth>, watch::Receiver<ReactorHealth>) {
    watch::channel(ReactorHealth::Starting)
}

/// When the reactor fires the graph: `WhenAny` or `WhenAll`.
///
/// The `#[reactor]` macro writes the same type as the `REACTION_MODE` of the
/// `Reactor` trait.
pub use cloacina_computation_graph::ReactionMode;

/// The input strategy: how the reactor handles data between two fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputStrategy {
    /// One slot per source. Each update writes over the slot. A fire always
    /// uses the newest values.
    Latest,
    /// The reactor keeps the boundaries in order and applies them to the cache
    /// one at a time. The graph runs after each boundary that meets the
    /// reaction criteria. With `WhenAny`, that is one traversal per boundary.
    Sequential,
}

/// The dirty flags: one boolean per source.
#[derive(Debug, Clone)]
pub(crate) struct DirtyFlags {
    pub(crate) flags: HashMap<SourceName, bool>,
    /// The flags started from a source list, and track only those sources
    /// (CLOACINA-T-1189).
    tracked: bool,
    /// The sources whose flags the current fire cleared (CLOACINA-T-1792). A
    /// state write during the fire stores them as set. So after a kill in the
    /// fire, the fire runs again.
    firing: std::collections::HashSet<SourceName>,
}

impl DirtyFlags {
    pub(crate) fn new() -> Self {
        Self {
            flags: HashMap::new(),
            tracked: false,
            firing: Default::default(),
        }
    }

    /// Makes dirty flags for the expected source names, all false at first.
    ///
    /// `WhenAll` needs this. `all_set()` then gives false until each expected
    /// source has sent a value, not only the sources seen so far. The flags
    /// track only these sources (CLOACINA-T-1189). `set` ignores another
    /// source, so a source that the criteria do not name never decides a
    /// fire.
    pub(crate) fn with_sources(sources: &[SourceName]) -> Self {
        let mut flags = HashMap::new();
        for source in sources {
            flags.insert(source.clone(), false);
        }
        Self {
            flags,
            tracked: true,
            firing: Default::default(),
        }
    }

    pub(crate) fn set(&mut self, source: SourceName, dirty: bool) {
        if self.tracked && !self.flags.contains_key(&source) {
            return;
        }
        self.flags.insert(source, dirty);
    }

    pub(crate) fn any_set(&self) -> bool {
        self.flags.values().any(|&v| v)
    }

    pub(crate) fn all_set(&self) -> bool {
        !self.flags.is_empty() && self.flags.values().all(|&v| v)
    }

    pub(crate) fn clear_all(&mut self) {
        for v in self.flags.values_mut() {
            *v = false;
        }
    }

    /// Clears the flags for a fire, and keeps the names of the set ones.
    fn start_fire(&mut self) {
        self.firing = self
            .flags
            .iter()
            .filter(|(_, set)| **set)
            .map(|(source, _)| source.clone())
            .collect();
        self.clear_all();
    }

    /// The fire ended: a state write no longer stores its flags as set.
    fn end_fire(&mut self) {
        self.firing.clear();
    }

    /// The flags for a state write, with the flags of the current fire.
    fn stored(&self) -> HashMap<SourceName, bool> {
        let mut flags = self.flags.clone();
        for source in &self.firing {
            flags.insert(source.clone(), true);
        }
        flags
    }
}

impl Default for DirtyFlags {
    fn default() -> Self {
        Self::new()
    }
}

/// The signals that the receiver sends to the executor.
#[derive(Debug, Clone, Copy)]
pub(crate) enum StrategySignal {
    /// A boundary came in: check the reaction criteria.
    BoundaryReceived,
    /// Fire, whatever the criteria. Only a manual operator command
    /// (`force_fire` or `fire_with`) sends it.
    ForceFire,
    /// Fire once with the values that the reactor restored (CLOACINA-T-1320):
    /// a `latest` reactor of a graph runner, after a restart. A firing that
    /// ran when the earlier reactor ended runs again. It is not a manual
    /// fire.
    RestoredFire,
}

/// The manual commands that the reactor takes.
#[derive(Debug)]
pub enum ManualCommand {
    /// Fire with the current cache.
    ForceFire,
    /// Fire with the given values, which replace the cache.
    FireWith(InputCache),
}

/// The source name of a persist barrier on the boundary channel of a reactor
/// (CLOACINA-T-1320). It is not a boundary. When the receiver of the reactor
/// gets it, the receiver stores the state of the reactor. It then answers the
/// oldest waiter of [`ReactorHandle::barriers`]. The channel is first in,
/// first out. So each boundary sent before the barrier is in the stored
/// state.
///
/// When the write fails, the receiver drops the waiter with no answer. The
/// scheduler sends a barrier for a checkpoint of a graph runner. A batch
/// accumulator sends one behind each batch (CLOACINA-T-1792).
pub(crate) const PERSIST_BARRIER_SOURCE: &str = "\u{0}cloacina.persist-barrier";

/// The waiters of the persist barriers of a reactor, oldest first.
pub(crate) type PersistBarriers = Arc<std::sync::Mutex<VecDeque<tokio::sync::oneshot::Sender<()>>>>;

// Client-facing WS command protocol — moved to `cloacina-api-types` in
// CLOACINA-T-0642 (COLLIERY-I-0112); re-exported here so existing paths keep working.
pub use cloacina_api_types::reactor::{ReactorCommand, ReactorResponse};

/// One fire of a reactor, as the "Recent fires" list of the operator view
/// shows it: the result, the time and the duration.
#[derive(Debug, Clone)]
pub struct FireRecord {
    /// The Unix time in milliseconds when the fire ended.
    pub fired_at_ms: i64,
    /// Whether the traversal completed. False means that it failed.
    pub ok: bool,
    /// The error of a failed fire.
    pub error: Option<String>,
    /// The wall-clock time of the traversal of this fire.
    pub duration_ms: u64,
    /// The input boundary values of this fire: source name → value. This is
    /// the snapshot that the graph ran on.
    pub inputs: std::collections::HashMap<String, serde_json::Value>,
    /// The terminal outputs of the graph, as JSON. Empty when the executor
    /// cannot serialize them (for example, on the Python reactor path), or on
    /// a failed fire.
    pub outputs: Vec<serde_json::Value>,
    /// Whether a manual operator command (`force_fire` or `fire_with`) caused
    /// this fire, not the criteria of the reactor over real boundary events.
    /// The UI marks such a fire.
    pub manual: bool,
}

/// Decodes the input snapshot of a fire to `source → JSON value`, for the
/// fire log. Each cache entry is a boundary frame `bincode(json_bytes)`: the
/// `encode_boundary_input` format that the FFI bridge decodes. So the function
/// takes the bincode `Vec<u8>` out of the frame, then parses it as JSON. If
/// that fails, it parses the frame itself as JSON (raw sources with no type).
/// If that also fails, the value is null.
pub(crate) fn capture_fire_inputs(
    snapshot: &cloacina_computation_graph::InputCache,
) -> std::collections::HashMap<String, serde_json::Value> {
    snapshot
        .entries_raw()
        .iter()
        .map(|(name, frame)| {
            let value = bincode::deserialize::<Vec<u8>>(frame)
                .ok()
                .and_then(|json_bytes| {
                    serde_json::from_slice::<serde_json::Value>(&json_bytes).ok()
                })
                .or_else(|| serde_json::from_slice::<serde_json::Value>(frame).ok())
                .unwrap_or(serde_json::Value::Null);
            (name.as_str().to_string(), value)
        })
        .collect()
}

/// How many recent fires the ring keeps. A new fire pushes out the oldest.
const FIRE_LOG_CAP: usize = 200;
/// How many buckets of one minute the activity heatmap keeps.
const FIRE_BUCKETS: usize = 60;

/// The counters and the last fires of a reactor, read at one moment
/// (CLOACINA-T-1400). `fires` and `failures` count each fire of `recent`.
#[derive(Debug, Clone, Default)]
pub struct FireSnapshot {
    /// The total of successful fires.
    pub fires: u64,
    /// The total of failed fires.
    pub failures: u64,
    /// The Unix time in milliseconds of the last fire, or `None` before the
    /// first one.
    pub last_fire_unix_ms: Option<i64>,
    /// The most recent fires, newest first.
    pub recent: Vec<FireRecord>,
}

/// The fire counters of a reactor. The running reactor and its
/// [`ReactorHandle`] share them. So the scheduler and the API can report live
/// activity: the total of fires and the wall-clock time of the last fire. A
/// caller gets the throughput from two `fires` samples.
///
/// The counters change only under the lock of `recent`, with the push of the
/// record of the fire (CLOACINA-T-1400). So a fire that a reader sees in the
/// ring is in the counters too.
#[derive(Debug, Default)]
pub struct ReactorStats {
    fires: std::sync::atomic::AtomicU64,
    /// The failed fires: the traversal gave an error.
    failures: std::sync::atomic::AtomicU64,
    /// The Unix time in milliseconds of the last fire. `0` means that the
    /// reactor never fired.
    last_fire_unix_ms: std::sync::atomic::AtomicI64,
    /// The ring of recent fires, the newest at the back.
    recent: std::sync::Mutex<std::collections::VecDeque<FireRecord>>,
    /// The fire count of each minute: `(minute_epoch, count)`, the oldest
    /// minute first.
    buckets: std::sync::Mutex<std::collections::VecDeque<(i64, u32)>>,
}

impl ReactorStats {
    /// Records a successful fire with its inputs and outputs. Gives the new
    /// total of successful fires.
    pub fn record_fire(
        &self,
        duration_ms: u64,
        inputs: std::collections::HashMap<String, serde_json::Value>,
        outputs: Vec<serde_json::Value>,
        manual: bool,
    ) -> u64 {
        self.push(
            FireRecord {
                fired_at_ms: chrono::Utc::now().timestamp_millis(),
                ok: true,
                error: None,
                duration_ms,
                inputs,
                outputs,
                manual,
            },
            &self.fires,
        )
    }

    /// Records a failed fire. The record still holds the inputs, so an
    /// operator can see what caused the failed fire.
    pub fn record_failure(
        &self,
        duration_ms: u64,
        error: String,
        inputs: std::collections::HashMap<String, serde_json::Value>,
        manual: bool,
    ) {
        self.push(
            FireRecord {
                fired_at_ms: chrono::Utc::now().timestamp_millis(),
                ok: false,
                error: Some(error),
                duration_ms,
                inputs,
                outputs: Vec::new(),
                manual,
            },
            &self.failures,
        );
    }

    /// Adds the record to the recent ring. Adds one to `counter` (the total of
    /// the record) and to the bucket of the current minute. Gives the new
    /// total. The ring, the counter and the time of the last fire
    /// change under one lock (CLOACINA-T-1400).
    fn push(&self, record: FireRecord, counter: &std::sync::atomic::AtomicU64) -> u64 {
        use std::sync::atomic::Ordering::Relaxed;
        let minute = record.fired_at_ms / 60_000;
        let total = {
            let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
            self.last_fire_unix_ms.store(record.fired_at_ms, Relaxed);
            recent.push_back(record);
            while recent.len() > FIRE_LOG_CAP {
                recent.pop_front();
            }
            counter.fetch_add(1, Relaxed) + 1
        };
        if let Ok(mut buckets) = self.buckets.lock() {
            match buckets.back_mut() {
                Some((m, c)) if *m == minute => *c += 1,
                _ => buckets.push_back((minute, 1)),
            }
            // Keep a little more than the window so reads can align cleanly.
            while buckets.len() > FIRE_BUCKETS + 4 {
                buckets.pop_front();
            }
        }
        total
    }

    /// The total of successful fires so far.
    pub fn fires(&self) -> u64 {
        self.fires.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The total of failed fires so far.
    pub fn failures(&self) -> u64 {
        self.failures.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The Unix time in milliseconds of the last fire, or `None` if the
    /// reactor has not fired yet.
    pub fn last_fire_unix_ms(&self) -> Option<i64> {
        match self
            .last_fire_unix_ms
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            0 => None,
            v => Some(v),
        }
    }

    /// The most recent fires, the newest first, up to `limit`.
    pub fn recent_fires(&self, limit: usize) -> Vec<FireRecord> {
        let recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.iter().rev().take(limit).cloned().collect()
    }

    /// The counters and the most recent fires (newest first, up to `limit`)
    /// at one moment (CLOACINA-T-1400). Use it where one answer shows a
    /// count and the fires together.
    pub fn snapshot(&self, limit: usize) -> FireSnapshot {
        let recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        FireSnapshot {
            fires: self.fires(),
            failures: self.failures(),
            last_fire_unix_ms: self.last_fire_unix_ms(),
            recent: recent.iter().rev().take(limit).cloned().collect(),
        }
    }

    /// The fires of each of the last `FIRE_BUCKETS` minutes, the oldest
    /// first, up to the current minute. A minute with no fire has 0.
    pub fn fire_timeseries(&self) -> Vec<u32> {
        let now_min = chrono::Utc::now().timestamp_millis() / 60_000;
        let counts: std::collections::HashMap<i64, u32> = self
            .buckets
            .lock()
            .map(|b| b.iter().copied().collect())
            .unwrap_or_default();
        (0..FIRE_BUCKETS as i64)
            .map(|i| {
                let minute = now_min - (FIRE_BUCKETS as i64 - 1 - i);
                counts.get(&minute).copied().unwrap_or(0)
            })
            .collect()
    }
}

/// The handle of a running reactor. It gives the shared state of the reactor
/// to the WebSocket handlers.
///
/// `ReactorRuntime::handle()` gives it, before the call of `run()`.
#[derive(Clone)]
pub struct ReactorHandle {
    /// The shared cache. The WebSocket handlers read it for GetState.
    pub cache: Arc<RwLock<InputCache>>,
    /// The pause flag. When it is true, the executor does not fire the
    /// graph.
    pub paused: Arc<AtomicBool>,
    /// The live fire counters.
    pub stats: Arc<ReactorStats>,
    /// The waiters of the reactor's persist barriers (CLOACINA-T-1320). The
    /// sender of a barrier adds one before it sends the barrier on the
    /// boundary channel.
    pub barriers: PersistBarriers,
}

impl ReactorHandle {
    /// Reads the current cache as a map that converts to JSON.
    pub async fn get_state(&self) -> HashMap<String, String> {
        let cache = self.cache.read().await;
        cache.entries_as_json()
    }

    /// The live counters: `(total_fires, last_fire_unix_ms)`.
    pub fn stats(&self) -> (u64, Option<i64>) {
        (self.stats.fires(), self.stats.last_fire_unix_ms())
    }

    /// Tells if the pause flag is on.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Pauses the reactor. It stops its fires, and continues to take
    /// boundaries.
    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    /// Resumes the reactor.
    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }
}

/// A hook that decides when a [`ReactorRuntime`] fires.
///
/// Give it to a reactor with [`with_evaluator`](ReactorRuntime::with_evaluator).
/// The executor then asks this decider on each boundary, INSTEAD of the
/// `WhenAny` or `WhenAll` criteria over the dirty flags. So an external
/// evaluator decides if the graph fires. An example is the sync `evaluate` of
/// a WASM reactor constructor, through `WasmReactorConstructor`.
///
/// Both strategies ask it (CLOACINA-T-1257). The strategy
/// [`InputStrategy::Latest`] asks on each boundary that comes in. The strategy
/// [`InputStrategy::Sequential`] asks on each queued boundary, after the
/// boundary is in the cache. A manual `ForceFire` always fires.
#[async_trait::async_trait]
pub trait ReactorFireDecider: Send + Sync {
    /// Decides from a snapshot of the current boundary cache of the reactor
    /// if the graph fires now.
    async fn should_fire(&self, snapshot: &InputCache) -> bool;
}

/// The compiled graph function, from `cloacina-computation-graph`.
pub use cloacina_computation_graph::CompiledGraphFn;

/// A reactor: the trigger that takes the boundaries of its accumulators and
/// fires a computation graph. At start, [`ReactorRuntime::run`] restores the cache,
/// the dirty flags and the `sequential` queue from its state store, when it
/// has one.
/// With the health receivers of its accumulators, it waits until each one is
/// healthy. The receiver task takes boundaries on `accumulator_rx` and
/// commands on `manual_rx`. With `latest`, it writes each boundary to the
/// cache and sets the dirty flag of the source. With `sequential`, it puts the
/// boundary on a queue.
///
/// The executor decides on each signal if the graph fires. The evaluator
/// decides when the reactor has one, else the reaction criteria over the dirty
/// flags. A fire calls the compiled graph function with a snapshot of the
/// cache, unless the pause flag is on. After each successful fire and at each persist
/// barrier, the reactor stores its state. Its [`ReactorHandle`] shares the
/// cache, the pause flag and the fire counters.
///
/// The doc of [`ReactorRuntime::run`] gives the steps of a run, its invariants, its
/// errors and its locking.
pub struct ReactorRuntime {
    /// The compiled graph function that a fire calls.
    graph: CompiledGraphFn,
    /// The reaction criteria.
    criteria: ReactionMode,
    /// The input strategy.
    input_strategy: InputStrategy,
    /// The channel of the boundaries from the accumulators.
    accumulator_rx: mpsc::Receiver<(SourceName, Vec<u8>)>,
    /// The channel of manual commands.
    manual_rx: mpsc::Receiver<ManualCommand>,
    /// The shutdown signal.
    shutdown: watch::Receiver<bool>,
    /// The shared cache. `ReactorHandle` also has it.
    cache: Arc<RwLock<InputCache>>,
    /// The pause flag. `ReactorHandle` also has it.
    paused: Arc<AtomicBool>,
    /// The expected source names. They are the start of `DirtyFlags` for
    /// `WhenAll`.
    expected_sources: Vec<SourceName>,
    /// The sources the criteria read (CLOACINA-T-1189). Empty: every
    /// expected source.
    criteria_sources: Vec<SourceName>,
    /// The sources whose boundaries are JSON (CLOACINA-T-1727). A firing row
    /// holds their value as plain JSON.
    source_factories: SourceFactories,
    /// The graph name: the key of the state in the store.
    graph_name: String,
    /// The store of the state of the reactor, and of its firings. `None`
    /// when the reactor has no store, for example in embedded use.
    store: Option<crate::reactor::state_store::StateHandle>,
    /// The tenant scope of the package of the reactor. It is the
    /// `reactor_firings.tenant_id` key of each firing row. `None` for a
    /// reactor across tenants, or an embedded reactor.
    tenant_id: Option<String>,
    /// The `reactor_firings.tenant_id` of a reactor with no tenant
    /// (CLOACINA-T-1224): the tenant of the runner in embedded use. Only the
    /// firing rows use it. The fire event still carries `tenant_id`.
    firing_tenant: Option<String>,
    /// The sender of the health state. `None` when nothing reads the health.
    health: Option<watch::Sender<ReactorHealth>>,
    /// The health receivers of the accumulators. The reactor uses them to
    /// wait at start, and to detect the degraded state.
    accumulator_health_rxs: Vec<(
        String,
        watch::Receiver<crate::accumulator::AccumulatorHealth>,
    )>,
    /// The live fire counters, shared with the `ReactorHandle`.
    stats: Arc<ReactorStats>,
    /// The waiters of persist barriers, shared with the `ReactorHandle`.
    barriers: PersistBarriers,
    /// An optional hook that decides each fire. When the reactor has one, the
    /// executor asks it, not the `WhenAny` or `WhenAll` criteria over the
    /// dirty flags. This applies under `Latest` and `Sequential` (CLOACINA-T-1257). The
    /// `evaluate` of a WASM reactor constructor connects here.
    evaluator: Option<Arc<dyn ReactorFireDecider>>,
    /// The most bytes of values in the queue of a `sequential` reactor
    /// (CLOACINA-T-1327). 0 means no cap.
    queue_max_bytes: u64,
    /// What the reactor waits for before its first fire (CLOACINA-T-1796).
    start_hold: StartHold,
}

impl ReactorRuntime {
    /// Makes a reactor runtime that runs `graph` with these criteria and this input strategy.
    /// It reads boundaries from `accumulator_rx` and manual commands from `manual_rx`. It stops
    /// on `shutdown`.
    pub fn new(
        graph: CompiledGraphFn,
        criteria: ReactionMode,
        input_strategy: InputStrategy,
        accumulator_rx: mpsc::Receiver<(SourceName, Vec<u8>)>,
        manual_rx: mpsc::Receiver<ManualCommand>,
        shutdown: watch::Receiver<bool>,
    ) -> Self {
        Self {
            graph,
            criteria,
            input_strategy,
            accumulator_rx,
            manual_rx,
            shutdown,
            cache: Arc::new(RwLock::new(InputCache::new())),
            paused: Arc::new(AtomicBool::new(false)),
            expected_sources: Vec::new(),
            criteria_sources: Vec::new(),
            source_factories: SourceFactories::new(),
            graph_name: String::new(),
            store: None,
            tenant_id: None,
            firing_tenant: None,
            health: None,
            accumulator_health_rxs: Vec::new(),
            stats: Arc::new(ReactorStats::default()),
            barriers: Arc::new(std::sync::Mutex::new(VecDeque::new())),
            evaluator: None,
            queue_max_bytes: 0,
            start_hold: StartHold::default(),
        }
    }

    /// Sets what the reactor waits for before its first fire
    /// (CLOACINA-T-1796).
    pub(crate) fn with_start_hold(mut self, hold: StartHold) -> Self {
        self.start_hold = hold;
        self
    }

    /// Caps the queue of a `sequential` reactor at `max_bytes` of values
    /// (CLOACINA-T-1327). At the cap, the reactor takes no boundary from its
    /// accumulators until the queue is shorter. 0 (the default) means no
    /// cap.
    pub(crate) fn with_queue_limit(mut self, max_bytes: u64) -> Self {
        self.queue_max_bytes = max_bytes;
        self
    }

    /// Sets the waiters of the persist barriers. The accumulators of the
    /// reactor share them (CLOACINA-T-1792).
    pub(crate) fn with_barriers(mut self, barriers: PersistBarriers) -> Self {
        self.barriers = barriers;
        self
    }

    /// Sets a hook that decides each fire.
    ///
    /// With it, the executor asks `evaluator.should_fire(snapshot)` on each
    /// boundary, under `Latest` and `Sequential`. It does not read the
    /// `WhenAny` or `WhenAll` criteria over the dirty flags. So the `evaluate`
    /// of a WASM reactor constructor becomes the firing criteria of the
    /// reactor.
    pub fn with_evaluator(mut self, evaluator: Arc<dyn ReactorFireDecider>) -> Self {
        self.evaluator = Some(evaluator);
        self
    }

    /// Sets the graph name, the key of the state in the store.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_graph_name(mut self, name: String) -> Self {
        self.graph_name = name;
        self
    }

    /// Sets the DAL as the store of the state of the reactor.
    pub fn with_dal(self, dal: crate::dal::unified::DAL) -> Self {
        self.with_state_store(dal.into())
    }

    /// Sets where the reactor keeps its state and writes its firings
    /// (CLOACINA-T-1318): the database, or the memory store of a graph
    /// runner.
    pub(crate) fn with_state_store(
        mut self,
        store: crate::reactor::state_store::StateHandle,
    ) -> Self {
        self.store = Some(store);
        self
    }

    /// Sets the tenant scope of the firings of the reactor.
    pub(crate) fn with_tenant_id(mut self, tenant_id: Option<String>) -> Self {
        self.tenant_id = tenant_id;
        self
    }

    /// Sets the tenant of the `reactor_firings` rows when the reactor has no
    /// tenant (CLOACINA-T-1224).
    pub(crate) fn with_firing_tenant(mut self, tenant: Option<String>) -> Self {
        self.firing_tenant = tenant;
        self
    }

    /// Sets the channel on which the reactor reports its health.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_health(mut self, health: watch::Sender<ReactorHealth>) -> Self {
        self.health = Some(health);
        self
    }

    /// Sets the expected source names, for the `WhenAll` criteria.
    ///
    /// The `DirtyFlags` start from them. So `all_set()` requires a value from
    /// each source before a fire, not only from the sources seen so far.
    pub fn with_expected_sources(mut self, sources: Vec<SourceName>) -> Self {
        self.expected_sources = sources;
        self
    }

    /// Sets the sources that the criteria read (CLOACINA-T-1189).
    ///
    /// `WhenAll` fires when each of them has a new value, and `WhenAny` when
    /// one of them has. A new value of another source updates the cache and
    /// does not fire. Empty (the default) means each expected source.
    pub(crate) fn with_criteria_sources(mut self, sources: Vec<SourceName>) -> Self {
        self.criteria_sources = sources;
        self
    }

    /// Sets the factories that give the JSON of the boundaries of the sources
    /// (CLOACINA-T-1727, CLOACINA-T-1737).
    pub(crate) fn with_source_factories(mut self, factories: SourceFactories) -> Self {
        self.source_factories = factories;
        self
    }

    /// Sets the health receivers of the accumulators, to wait at start and to
    /// detect the degraded state.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_accumulator_health(
        mut self,
        rxs: Vec<(
            String,
            watch::Receiver<crate::accumulator::AccumulatorHealth>,
        )>,
    ) -> Self {
        self.accumulator_health_rxs = rxs;
        self
    }

    /// Gives a handle to the shared state of this reactor.
    ///
    /// Call it before `run()`. The WebSocket handlers use the handle for the
    /// GetState, Pause and Resume operations.
    pub(crate) fn handle(&self) -> ReactorHandle {
        ReactorHandle {
            cache: self.cache.clone(),
            paused: self.paused.clone(),
            stats: self.stats.clone(),
            barriers: self.barriers.clone(),
        }
    }

    /// Runs the reactor until shutdown. It starts the receiver task, and runs
    /// the executor on the current task.
    ///
    /// The steps, in this order:
    /// 1. Report `Starting`. Restore the cache, the dirty flags and the
    ///    `sequential` queue from the store (`restore_state`).
    /// 2. Wait until each accumulator is healthy, in `Warming`
    ///    (`wait_for_accumulators`). Then report `Live`, and start
    ///    the task that watches the health of the accumulators.
    /// 3. Start the receiver task (`BoundaryReceiver::run`). It takes the
    ///    boundaries and the manual commands, and sends a signal to the
    ///    executor for each one.
    /// 4. Run the executor (`FireExecutor::run`). On each signal, it
    ///    decides if the graph fires, and fires it.
    ///
    /// # Invariants
    ///
    /// - The executor fires the graph only on the current task. So two fires
    ///   of one reactor never run at the same time.
    /// - A fire gets a snapshot of the cache. The dirty flags clear before
    ///   the graph runs.
    /// - The executor reads the pause flag when a signal comes in. When the
    ///   flag is on, it fires nothing for that signal. A `latest` reactor
    ///   drops the signal. A `sequential` reactor keeps its queue, and drains
    ///   it on the next signal after resume. A drain that started before the
    ///   pause runs to its end.
    /// - A `sequential` boundary stays at the front of the queue until its
    ///   fire ends. So a state write during the fire keeps it.
    /// - The reactor writes its state after each fire, before each drain of
    ///   the `sequential` queue, at each persist barrier and at shutdown. A
    ///   state write during a fire stores the boundaries of the fire as not
    ///   run.
    /// - The executor fires nothing before the packages of its graphs had time
    ///   to load (CLOACINA-T-1796). The receiver task takes and stores events
    ///   in that time. See [`start_hold`](crate::reactor::start_hold).
    /// - At start, a restored queue drains, and restored dirty flags fire the
    ///   graph when they meet the criteria. No new boundary is necessary.
    /// - At shutdown, the receiver task takes each boundary in the channel
    ///   before the last state write.
    /// - A manual `ForceFire` or `FireWith` fires without the criteria or the
    ///   evaluator. Under `sequential`, it runs each queued boundary, and
    ///   with an empty queue it runs nothing.
    ///
    /// # Errors
    ///
    /// The function returns no error, and a failure does not stop it:
    /// - A failed fire goes to the log and to the failure counter of the
    ///   [`ReactorStats`].
    /// - A failed state write goes to the log and to the metric
    ///   `cloacina_reactor_persist_failures_total`. After 5 failures in a row,
    ///   the health goes to `Degraded`. The next successful write sets it back
    ///   to `Live`.
    /// - A failed firing row goes to the log.
    /// - State in the store that the reactor cannot read goes to the log, and
    ///   the reactor starts with that part empty.
    ///
    /// A shutdown before each accumulator is healthy ends the function. It
    /// then fires nothing and writes no state.
    ///
    /// # Locking
    ///
    /// The cache, the dirty flags and the `sequential` queue each have an
    /// async `RwLock`. The receiver task, the executor and the
    /// [`ReactorHandle`] share them.
    ///
    /// A step holds one of these locks at a time. The one exception is a
    /// state write. It holds the read locks of the cache, the dirty flags and
    /// the queue, in that order. No step holds a lock across a call of the
    /// graph or the evaluator.
    ///
    /// Each state write holds a lock of its own from the read of the state to
    /// the end of the write. So an older state never replaces a newer one.
    ///
    /// Each step takes the mutex of the persist barriers only to remove a
    /// waiter.
    pub async fn run(mut self) {
        let strategy_label = self.strategy_label();
        self.report_health(ReactorHealth::Starting);
        let restored = self.restore_state().await;
        let dirty = Arc::new(RwLock::new(self.dirty_flags(restored.dirty)));
        if !self.wait_for_accumulators().await {
            drop_waiters(&self.barriers);
            return;
        }
        self.report_health(ReactorHealth::Live);
        let _health_watch = self.spawn_health_watch();

        // CLOACINA-T-0915: the queue starts with the queue that the last
        // state write kept. CLOACINA-T-1327: the cap is for the queue of a
        // `sequential` reactor.
        let restored_seq = restored.seq.unwrap_or_default();
        let room = Arc::new(QueueRoom::new(
            match self.input_strategy {
                InputStrategy::Sequential => self.queue_max_bytes,
                InputStrategy::Latest => 0,
            },
            restored_seq.iter().map(|(_, bytes)| bytes.len()).sum(),
        ));
        let seq_queue: SeqQueue = Arc::new(RwLock::new(restored_seq));

        let (strategy_tx, strategy_rx) = mpsc::channel::<StrategySignal>(64);
        // CLOACINA-T-1320: a `latest` reactor whose store asks for it fires
        // once with what it restored. The dirty flags are cleared before a
        // firing, so a firing that was cut off left no mark to fire from.
        let stored_work = if restored.values
            && matches!(self.input_strategy, InputStrategy::Latest)
            && self.store.as_ref().is_some_and(|s| s.fire_after_restore())
        {
            let _ = strategy_tx.try_send(StrategySignal::RestoredFire);
            true
        } else if !seq_queue.read().await.is_empty()
            || (matches!(self.input_strategy, InputStrategy::Latest)
                && dirty.read().await.any_set())
        {
            // CLOACINA-T-1792: what the earlier reactor took and did not run.
            let _ = strategy_tx.try_send(StrategySignal::BoundaryReceived);
            true
        } else {
            false
        };

        let writer = StateWriter {
            store: self.store.clone(),
            graph_name: self.graph_name.clone(),
            cache: self.cache.clone(),
            dirty: dirty.clone(),
            // COLLIERY-I-0107 / CLOACINA-T-0590: the count of state write
            // failures in a row.
            persist_streak: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            health: self.health.clone(),
            one_write: Arc::default(),
        };
        let receiver = BoundaryReceiver {
            accumulator_rx: self.accumulator_rx,
            manual_rx: self.manual_rx,
            shutdown: self.shutdown.clone(),
            input_strategy: self.input_strategy.clone(),
            seq_queue: seq_queue.clone(),
            room: room.clone(),
            strategy_tx,
            last_received_at: HashMap::new(),
            barriers: self.barriers.clone(),
            writer: writer.clone(),
        };
        let receiver_handle = tokio::spawn(receiver.run());

        let last_writer = writer.clone();
        let last_queue = seq_queue.clone();
        let executor = FireExecutor {
            graph: self.graph.clone(),
            criteria: self.criteria,
            input_strategy: self.input_strategy,
            evaluator: self.evaluator.clone(),
            paused: self.paused.clone(),
            seq_queue,
            room,
            firing_tenant: self.tenant_id.clone().or(self.firing_tenant.clone()),
            source_factories: self.source_factories.clone(),
            stats: self.stats.clone(),
            strategy_label,
            writer,
        };
        let hold = self.start_hold.wait(&self.graph_name, stored_work);
        executor.run(strategy_rx, self.shutdown.clone(), hold).await;

        // CLOACINA-T-1792: the receiver takes what is in the channel before the
        // last write, so the next start has it.
        let _ = receiver_handle.await;
        last_writer.persist(Some(&last_queue)).await;
        drop_waiters(&self.barriers);
    }

    /// The `strategy` label of the metric `cloacina_reactor_fires_total`. It
    /// has three values: `sequential`, `when_any` (`latest` with `WhenAny`)
    /// and `when_all` (`latest` with `WhenAll`).
    fn strategy_label(&self) -> &'static str {
        match (&self.input_strategy, &self.criteria) {
            (InputStrategy::Sequential, _) => "sequential",
            (InputStrategy::Latest, ReactionMode::WhenAny) => "when_any",
            (InputStrategy::Latest, ReactionMode::WhenAll) => "when_all",
        }
    }

    /// Sends `state` on the health channel, when the reactor has one.
    fn report_health(&self, state: ReactorHealth) {
        if let Some(ref health) = self.health {
            let _ = health.send(state);
        }
    }

    /// Restores the state of the reactor from its store: the cache, the
    /// dirty flags and the `sequential` queue (CLOACINA-T-0915). The
    /// reactor writes them before each drain, so a crash during a drain
    /// loses no boundary.
    ///
    /// With no store or no graph name, the function restores nothing. A failed load
    /// goes to the log, and the reactor starts empty.
    async fn restore_state(&self) -> RestoredState {
        let mut restored = RestoredState::default();
        let Some(ref store) = self.store else {
            return restored;
        };
        if self.graph_name.is_empty() {
            return restored;
        }
        match store.load_reactor_state(&self.graph_name).await {
            Ok(Some(row)) => {
                restored = self.restore_row(store.reactor_state_format(), row).await;
            }
            Ok(None) => {
                tracing::debug!(graph = %self.graph_name, "no persisted reactor state found");
            }
            Err(e) => {
                tracing::warn!(graph = %self.graph_name, "failed to load reactor state: {}", e);
            }
        }
        restored
    }

    /// Decodes one stored state row. It writes the cache entries to the
    /// cache, and gives the dirty flags and the queue. A part that does not
    /// decode stays empty.
    // Cognitive complexity 36 (limit 25), 8 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn restore_row(
        &self,
        format: crate::reactor::state_store::ReactorStateFormat,
        (cache_data, dirty_data, seq_data): crate::reactor::state_store::ReactorStateRow,
    ) -> RestoredState {
        let mut restored = RestoredState::default();
        if let Ok(entries) = format.decode::<HashMap<SourceName, Vec<u8>>>(&cache_data) {
            let mut c = self.cache.write().await;
            restored.values = !entries.is_empty();
            for (source, bytes) in entries {
                c.update(source, bytes);
            }
            tracing::info!(graph = %self.graph_name, "reactor cache restored from DAL");
        }
        match serde_json::from_slice::<HashMap<SourceName, bool>>(&dirty_data) {
            Ok(flags) => restored.dirty = Some(flags),
            Err(e) => {
                tracing::warn!(graph = %self.graph_name, "persisted dirty flags unreadable (starting clean): {}", e);
            }
        }
        if let Some(seq_bytes) = seq_data {
            match format.decode::<VecDeque<(SourceName, Vec<u8>)>>(&seq_bytes) {
                Ok(q) if !q.is_empty() => {
                    tracing::info!(
                        graph = %self.graph_name,
                        items = q.len(),
                        "sequential queue restored from DAL"
                    );
                    restored.seq = Some(q);
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(graph = %self.graph_name, "persisted sequential queue unreadable (starting empty): {}", e);
                }
            }
        }
        restored
    }

    /// Makes the dirty flags. They track the sources that the criteria read
    /// (CLOACINA-T-1189): the criteria sources, else the expected sources.
    /// The restored flags go on top. When the reactor has a list of tracked
    /// sources, it drops a restored flag of a source that is not in the list.
    /// So that flag cannot change `all_set()`.
    fn dirty_flags(&self, restored: Option<HashMap<SourceName, bool>>) -> DirtyFlags {
        let tracked_sources = if self.criteria_sources.is_empty() {
            &self.expected_sources
        } else {
            &self.criteria_sources
        };
        let mut flags = if tracked_sources.is_empty() {
            DirtyFlags::new()
        } else {
            DirtyFlags::with_sources(tracked_sources)
        };
        for (source, set) in restored.unwrap_or_default() {
            if tracked_sources.is_empty() || flags.flags.contains_key(&source) {
                flags.set(source, set);
            }
        }
        flags
    }

    /// Waits until each accumulator is `Live` or `SocketOnly`, and reports
    /// `Warming` with the healthy and the waiting accumulators. It reads the
    /// health receivers each 100 ms. With no health receivers, it returns at
    /// once.
    ///
    /// Gives false when the shutdown signal comes first.
    async fn wait_for_accumulators(&self) -> bool {
        use crate::accumulator::AccumulatorHealth;
        if self.accumulator_health_rxs.is_empty() {
            return true;
        }
        let all_names: Vec<String> = self
            .accumulator_health_rxs
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        let mut healthy_set: std::collections::HashSet<String> = std::collections::HashSet::new();
        self.report_health(ReactorHealth::Warming {
            healthy: vec![],
            waiting: all_names.clone(),
        });
        let mut shutdown_gate = self.shutdown.clone();
        loop {
            for (name, rx) in &self.accumulator_health_rxs {
                if matches!(
                    *rx.borrow(),
                    AccumulatorHealth::Live | AccumulatorHealth::SocketOnly
                ) {
                    healthy_set.insert(name.clone());
                }
            }
            if healthy_set.len() >= all_names.len() {
                return true;
            }
            tokio::select! {
                _ = shutdown_gate.changed() => {
                    tracing::debug!(graph = %self.graph_name, "shutdown during startup gating");
                    return false;
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
            }
            let waiting: Vec<String> = all_names
                .iter()
                .filter(|n| !healthy_set.contains(*n))
                .cloned()
                .collect();
            self.report_health(ReactorHealth::Warming {
                healthy: healthy_set.iter().cloned().collect(),
                waiting,
            });
        }
    }

    /// Starts the task that watches the health of the accumulators, when
    /// the reactor has a health channel. It takes the health receivers.
    fn spawn_health_watch(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let health = self.health.clone()?;
        Some(tokio::spawn(watch_accumulator_health(
            health,
            std::mem::take(&mut self.accumulator_health_rxs),
            self.shutdown.clone(),
            self.graph_name.clone(),
        )))
    }
}

/// Drops the waiters of a reactor that ended: no barrier answers them.
fn drop_waiters(barriers: &PersistBarriers) {
    barriers.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// What [`ReactorRuntime::restore_state`] read from the store.
#[derive(Default)]
struct RestoredState {
    /// Whether the restored cache has a value.
    values: bool,
    /// The restored dirty flags.
    dirty: Option<HashMap<SourceName, bool>>,
    /// The restored `sequential` queue. `None` when it is empty.
    seq: Option<VecDeque<(SourceName, Vec<u8>)>>,
}

/// Each second until shutdown, reads the health of each accumulator. When
/// one or more are `Disconnected`, the reactor goes to `Degraded` with their
/// names. When none is, a `Degraded` reactor goes back to `Live`. With no
/// accumulators, the task only waits for shutdown.
async fn watch_accumulator_health(
    health_tx: watch::Sender<ReactorHealth>,
    acc_rxs: Vec<(
        String,
        watch::Receiver<crate::accumulator::AccumulatorHealth>,
    )>,
    mut shutdown: watch::Receiver<bool>,
    graph_name: String,
) {
    use crate::accumulator::AccumulatorHealth;
    if acc_rxs.is_empty() {
        let _ = shutdown.changed().await;
        return;
    }
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
        }
        let disconnected: Vec<String> = acc_rxs
            .iter()
            .filter(|(_, rx)| matches!(*rx.borrow(), AccumulatorHealth::Disconnected))
            .map(|(name, _)| name.clone())
            .collect();
        let degraded = matches!(&*health_tx.borrow(), ReactorHealth::Degraded { .. });
        if disconnected.is_empty() {
            if degraded {
                tracing::info!(graph = %graph_name, "all accumulators recovered — back to Live");
                let _ = health_tx.send(ReactorHealth::Live);
            }
        } else {
            if !degraded {
                tracing::warn!(graph = %graph_name, ?disconnected, "accumulator(s) disconnected — entering Degraded mode");
            }
            let _ = health_tx.send(ReactorHealth::Degraded { disconnected });
        }
    }
}

/// Writes the state of a reactor to its store. The receiver task and the
/// executor each have a copy, and share the count of failures in a row.
#[derive(Clone)]
struct StateWriter {
    store: Option<crate::reactor::state_store::StateHandle>,
    graph_name: String,
    cache: Arc<RwLock<InputCache>>,
    dirty: Arc<RwLock<DirtyFlags>>,
    persist_streak: Arc<std::sync::atomic::AtomicU32>,
    health: Option<watch::Sender<ReactorHealth>>,
    /// Held for the time of one write (CLOACINA-T-1792). The receiver task
    /// and the executor write at the same time, and the newer state must be
    /// the last one.
    one_write: Arc<tokio::sync::Mutex<()>>,
}

impl StateWriter {
    /// Writes the cache, the dirty flags and, when given, the `sequential`
    /// queue. Gives false when the write failed. See
    /// [`persist_reactor_state`].
    async fn persist(&self, seq_queue: Option<&SeqQueue>) -> bool {
        let _one_write = self.one_write.lock().await;
        persist_reactor_state(
            &self.store,
            &self.graph_name,
            &self.cache,
            &self.dirty,
            seq_queue,
            &self.persist_streak,
            &self.health,
        )
        .await
    }
}

/// The receiver task of a reactor. It takes the boundaries of the
/// accumulators and the manual commands, and sends one signal to the
/// executor for each.
struct BoundaryReceiver {
    accumulator_rx: mpsc::Receiver<(SourceName, Vec<u8>)>,
    manual_rx: mpsc::Receiver<ManualCommand>,
    shutdown: watch::Receiver<bool>,
    input_strategy: InputStrategy,
    seq_queue: SeqQueue,
    room: Arc<QueueRoom>,
    strategy_tx: mpsc::Sender<StrategySignal>,
    /// The last time a boundary of each source came in, for the metric
    /// `cloacina_reactor_cache_age_seconds`.
    last_received_at: HashMap<SourceName, std::time::Instant>,
    barriers: PersistBarriers,
    writer: StateWriter,
}

impl BoundaryReceiver {
    /// Takes boundaries and commands until shutdown.
    ///
    /// CLOACINA-T-1327: the task holds a `sequential` boundary that finds the
    /// queue at its cap. While it holds one, it takes no other boundary. It
    /// puts the held boundary on the queue when the queue has room. Each
    /// `QUEUE_FULL_NUDGE` while it holds one, it asks the executor to drain.
    async fn run(mut self) {
        let mut held: Option<(SourceName, Vec<u8>)> = None;
        loop {
            if held
                .as_ref()
                .is_some_and(|(_, bytes)| self.room.fits(bytes.len()))
                && let Some((source, bytes)) = held.take()
            {
                self.room.push(&self.seq_queue, source, bytes).await;
                let _ = self
                    .strategy_tx
                    .send(StrategySignal::BoundaryReceived)
                    .await;
            }
            tokio::select! {
                () = self.room.freed.notified(), if held.is_some() => {}
                () = tokio::time::sleep(QUEUE_FULL_NUDGE), if held.is_some() => {
                    let _ = self.strategy_tx.try_send(StrategySignal::BoundaryReceived);
                }
                Some((source, bytes)) = self.accumulator_rx.recv(), if held.is_none() => {
                    held = self.take_boundary(source, bytes).await;
                }
                Some(cmd) = self.manual_rx.recv() => {
                    self.take_command(cmd).await;
                }
                _ = self.shutdown.changed() => {
                    tracing::debug!("reactor receiver shutting down");
                    break;
                }
            }
        }
        self.take_the_rest(held).await;
    }

    /// Takes each boundary that is in the channel at shutdown, and the held
    /// one (CLOACINA-T-1792). The queue cap does not apply: the executor
    /// drains the queue no more, and the last state write keeps it.
    async fn take_the_rest(&mut self, mut held: Option<(SourceName, Vec<u8>)>) {
        self.accumulator_rx.close();
        loop {
            if let Some((source, bytes)) = held.take() {
                self.room.push(&self.seq_queue, source, bytes).await;
            }
            let Some((source, bytes)) = self.accumulator_rx.recv().await else {
                break;
            };
            held = self.take_boundary(source, bytes).await;
        }
    }

    /// Takes one boundary. Under `latest`, it writes the value to the cache
    /// and sets the dirty flag of the source. Under `sequential`, it puts the
    /// boundary on the queue. Then it signals the executor.
    ///
    /// Gives the boundary back when the queue is at its cap. A persist
    /// barrier is not a boundary: see [`Self::answer_persist_barriers`].
    async fn take_boundary(
        &mut self,
        source: SourceName,
        bytes: Vec<u8>,
    ) -> Option<(SourceName, Vec<u8>)> {
        if source.as_str() == PERSIST_BARRIER_SOURCE {
            return self.answer_persist_barriers().await;
        }
        self.keep_boundary(source, bytes).await
    }

    /// The part of [`Self::take_boundary`] for a boundary that is not a
    /// barrier.
    async fn keep_boundary(
        &mut self,
        source: SourceName,
        bytes: Vec<u8>,
    ) -> Option<(SourceName, Vec<u8>)> {
        self.record_arrival(&source);
        match self.input_strategy {
            InputStrategy::Latest => {
                self.writer
                    .cache
                    .write()
                    .await
                    .update(source.clone(), bytes);
                self.writer.dirty.write().await.set(source, true);
            }
            InputStrategy::Sequential => {
                if !self.room.fits(bytes.len()) {
                    tracing::debug!(
                        graph = %self.writer.graph_name,
                        "the sequential queue is at its cap: no boundary is taken until it is shorter"
                    );
                    return Some((source, bytes));
                }
                self.room.push(&self.seq_queue, source, bytes).await;
            }
        }
        let _ = self
            .strategy_tx
            .send(StrategySignal::BoundaryReceived)
            .await;
        None
    }

    /// CLOACINA-T-1320: writes the state, with each boundary taken before the
    /// barrier, and answers the oldest waiter. After a failed write, it drops
    /// the waiter with no answer.
    ///
    /// CLOACINA-T-1794: first it takes what is in the channel. One write then
    /// answers the barriers of many boundaries. Gives a boundary back when the
    /// queue is at its cap, as [`Self::take_boundary`] does.
    async fn answer_persist_barriers(&mut self) -> Option<(SourceName, Vec<u8>)> {
        let mut barriers = 1;
        let mut held = None;
        for _ in 0..self.accumulator_rx.len() {
            let Ok((source, bytes)) = self.accumulator_rx.try_recv() else {
                break;
            };
            if source.as_str() == PERSIST_BARRIER_SOURCE {
                barriers += 1;
                continue;
            }
            held = self.keep_boundary(source, bytes).await;
            if held.is_some() {
                break;
            }
        }
        let stored = self.writer.persist(Some(&self.seq_queue)).await;
        let mut waiters = self.barriers.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..barriers {
            if let Some(waiter) = waiters.pop_front()
                && stored
            {
                let _ = waiter.send(());
            }
        }
        held
    }

    /// Records the time of a boundary of `source`, and sets the cache age of
    /// each known source. A source that sends nothing so shows its age with
    /// no separate timer.
    fn record_arrival(&mut self, source: &SourceName) {
        let now = std::time::Instant::now();
        self.last_received_at.insert(source.clone(), now);
        let graph_name = &self.writer.graph_name;
        for (src, ts) in self.last_received_at.iter() {
            let age = now.saturating_duration_since(*ts).as_secs_f64();
            metrics::gauge!(
                "cloacina_reactor_cache_age_seconds",
                "graph" => graph_name.clone(),
                "reactor" => graph_name.clone(),
                "source" => src.as_str().to_string(),
            )
            .set(age);
        }
    }

    /// Takes one manual command. `FireWith` replaces the cache first. Each
    /// command sends `ForceFire` to the executor.
    async fn take_command(&self, cmd: ManualCommand) {
        if let ManualCommand::FireWith(new_cache) = cmd {
            self.writer.cache.write().await.replace_all(new_cache);
        }
        let _ = self.strategy_tx.send(StrategySignal::ForceFire).await;
    }
}

/// The executor of a reactor. It takes the signals of the receiver task,
/// decides each fire and calls the compiled graph function.
struct FireExecutor {
    graph: CompiledGraphFn,
    criteria: ReactionMode,
    input_strategy: InputStrategy,
    /// CLOACINA-T-0828, CLOACINA-T-1257: when set, it decides each fire in
    /// place of the criteria.
    evaluator: Option<Arc<dyn ReactorFireDecider>>,
    paused: Arc<AtomicBool>,
    seq_queue: SeqQueue,
    room: Arc<QueueRoom>,
    /// The tenant of the firing rows.
    firing_tenant: Option<String>,
    /// The sources that a firing row holds as plain JSON.
    source_factories: SourceFactories,
    /// Shared with the `ReactorHandle`.
    stats: Arc<ReactorStats>,
    strategy_label: &'static str,
    writer: StateWriter,
}

/// Takes the signals that come in before `hold` ends, in order. The receiver
/// task waits for room in the channel, so the signals cannot stay there. Many
/// boundaries in a row give one signal: one drain or one evaluation covers
/// them.
///
/// Gives `None` when the shutdown signal comes first.
async fn signals_of_hold(
    strategy_rx: &mut mpsc::Receiver<StrategySignal>,
    shutdown: &mut watch::Receiver<bool>,
    hold: impl Future<Output = ()>,
) -> Option<Vec<StrategySignal>> {
    let mut held: Vec<StrategySignal> = Vec::new();
    tokio::pin!(hold);
    loop {
        tokio::select! {
            Some(signal) = strategy_rx.recv() => {
                let covered = matches!(signal, StrategySignal::BoundaryReceived)
                    && matches!(held.last(), Some(StrategySignal::BoundaryReceived));
                if !covered {
                    held.push(signal);
                }
            }
            () = &mut hold => return Some(held),
            _ = shutdown.changed() => return None,
        }
    }
}

/// The data of one fire that the executor records after the graph returns:
/// the inputs and the start time.
struct FireStart {
    inputs: HashMap<String, serde_json::Value>,
    started: std::time::Instant,
}

impl FireExecutor {
    /// Takes signals until shutdown. It acts on the first one when `hold`
    /// ends.
    async fn run(
        self,
        mut strategy_rx: mpsc::Receiver<StrategySignal>,
        mut shutdown: watch::Receiver<bool>,
        hold: impl Future<Output = ()>,
    ) {
        let Some(held) = signals_of_hold(&mut strategy_rx, &mut shutdown, hold).await else {
            tracing::debug!("reactor executor shut down before its first fire");
            return;
        };
        for signal in held {
            self.act(signal).await;
        }
        loop {
            tokio::select! {
                Some(signal) = strategy_rx.recv() => self.act(signal).await,
                _ = shutdown.changed() => {
                    tracing::debug!("reactor executor shutting down");
                    break;
                }
            }
        }
    }

    /// Acts on one signal, as the input strategy says.
    async fn act(&self, signal: StrategySignal) {
        // CLOACINA-T-0776: only a manual command sends `ForceFire`, so its
        // fire is a manual one.
        let is_manual = matches!(signal, StrategySignal::ForceFire);
        match self.input_strategy {
            InputStrategy::Latest => self.fire_latest(signal, is_manual).await,
            InputStrategy::Sequential => self.drain_sequential(is_manual).await,
        }
    }

    /// Whether the dirty flags meet the reaction criteria.
    fn criteria_met(&self, dirty: &DirtyFlags) -> bool {
        match self.criteria {
            ReactionMode::WhenAny => dirty.any_set(),
            ReactionMode::WhenAll => dirty.all_set(),
        }
    }

    /// Asks the evaluator if the graph fires on the current cache.
    async fn evaluate(&self, evaluator: &Arc<dyn ReactorFireDecider>) -> bool {
        let snap = self.writer.cache.read().await.snapshot();
        evaluator.should_fire(&snap).await
    }

    /// The `latest` strategy: on a boundary, the evaluator decides, else the
    /// criteria over the dirty flags. A manual or restored fire always fires.
    /// When the graph fires and the pause flag is off, it runs once on a snapshot of
    /// the cache. Then it writes the state with no queue.
    async fn fire_latest(&self, signal: StrategySignal, is_manual: bool) {
        let should_run = match signal {
            StrategySignal::BoundaryReceived => match self.evaluator {
                Some(ref ev) => self.evaluate(ev).await,
                None => self.criteria_met(&*self.writer.dirty.read().await),
            },
            StrategySignal::ForceFire | StrategySignal::RestoredFire => true,
        };
        if !should_run || self.paused.load(Ordering::SeqCst) {
            return;
        }
        let snapshot = self.writer.cache.read().await.snapshot();
        self.writer.dirty.write().await.start_fire();
        let (result, fire) = self.traverse(snapshot).await;
        self.writer.dirty.write().await.end_fire();
        match &result {
            GraphResult::Completed { outputs_json, .. } => {
                self.complete(fire, outputs_json, is_manual);
            }
            GraphResult::Error(e) => {
                self.record_failure(fire, e, is_manual);
                tracing::error!(graph = %self.writer.graph_name, "graph execution failed: {}", e);
            }
        }
        self.writer.persist(None).await;
    }

    /// The `sequential` strategy. When paused, it does nothing. Else it
    /// writes the state with the queue, then drains the queue in order.
    ///
    /// CLOACINA-T-1225: each boundary updates the cache and sets its dirty
    /// flag. The graph runs when the criteria are met. CLOACINA-T-1257: an
    /// evaluator, when the reactor has one, decides once for each boundary in
    /// place of the criteria. A manual fire runs each queued boundary.
    ///
    /// When the last boundaries went into the cache with no run, it writes
    /// the state again.
    async fn drain_sequential(&self, is_manual: bool) {
        if self.paused.load(Ordering::SeqCst) {
            return;
        }
        // Write the queue BEFORE the drain: a crash during the drain loses no
        // boundary.
        self.writer.persist(Some(&self.seq_queue)).await;
        let mut absorbed = false;
        // CLOACINA-T-1320: the boundary stays at the front of the queue until
        // its fire ends. A state write during the fire (a checkpoint barrier
        // of a runner) keeps it, so a crash in the fire runs it again.
        loop {
            let item = self.seq_queue.read().await.front().cloned();
            let Some((source, bytes)) = item else { break };
            if !self.take_queued_boundary(source, bytes, is_manual).await {
                absorbed = true;
                self.room.pop(&self.seq_queue).await;
                continue;
            }
            absorbed = false;
            self.fire_queued(is_manual).await;
        }
        if absorbed {
            self.writer.persist(Some(&self.seq_queue)).await;
        }
    }

    /// Writes one queued boundary to the cache and sets its dirty flag.
    /// Gives whether the graph fires on it.
    async fn take_queued_boundary(
        &self,
        source: SourceName,
        bytes: Vec<u8>,
        is_manual: bool,
    ) -> bool {
        self.writer
            .cache
            .write()
            .await
            .update(source.clone(), bytes);
        let criteria_met = {
            let mut d = self.writer.dirty.write().await;
            d.set(source, true);
            self.criteria_met(&d)
        };
        if is_manual {
            true
        } else if let Some(ref ev) = self.evaluator {
            self.evaluate(ev).await
        } else {
            criteria_met
        }
    }

    /// Fires the graph on the front boundary of the queue. The boundary
    /// leaves the queue when the fire ends. Then it writes the state with the
    /// queue.
    async fn fire_queued(&self, is_manual: bool) {
        let snapshot = self.writer.cache.read().await.snapshot();
        self.writer.dirty.write().await.start_fire();
        let (result, fire) = self.traverse(snapshot).await;
        // The fire is over: the boundary leaves the queue.
        self.writer.dirty.write().await.end_fire();
        self.room.pop(&self.seq_queue).await;
        match &result {
            GraphResult::Completed { outputs_json, .. } => {
                self.complete(fire, outputs_json, is_manual);
            }
            GraphResult::Error(e) => {
                self.record_failure(fire, e, is_manual);
                tracing::error!("graph execution failed: {}", e);
            }
        }
        self.writer.persist(Some(&self.seq_queue)).await;
    }

    /// Runs one traversal of the graph on `snapshot`. It writes the firing
    /// row first, and records the fire metrics after.
    async fn traverse(&self, snapshot: InputCache) -> (GraphResult, FireStart) {
        let graph_name = &self.writer.graph_name;
        let started = std::time::Instant::now();
        write_reactor_firing(
            &self.writer.store,
            &self.firing_tenant,
            graph_name,
            &snapshot,
            &self.source_factories,
        )
        .await;
        // CLOACINA-T-0775: capture the inputs before the graph takes the
        // snapshot.
        let inputs = capture_fire_inputs(&snapshot);
        let result = (self.graph)(snapshot).await;
        metrics::counter!(
            "cloacina_reactor_fires_total",
            "graph" => graph_name.clone(),
            "reactor" => graph_name.clone(),
            "strategy" => self.strategy_label,
        )
        .increment(1);
        metrics::histogram!(
            "cloacina_reactor_fire_duration_seconds",
            "graph" => graph_name.clone(),
            "reactor" => graph_name.clone(),
        )
        .record(started.elapsed().as_secs_f64());
        (result, FireStart { inputs, started })
    }

    /// Records a successful fire.
    fn complete(&self, fire: FireStart, outputs_json: &[serde_json::Value], is_manual: bool) {
        let fires = self.stats.record_fire(
            fire.started.elapsed().as_millis() as u64,
            fire.inputs,
            outputs_json.to_vec(),
            is_manual,
        );
        tracing::info!(graph = %self.writer.graph_name, fires, "graph execution completed");
    }

    /// Records a failed fire.
    fn record_failure(
        &self,
        fire: FireStart,
        error: &cloacina_computation_graph::GraphError,
        is_manual: bool,
    ) {
        self.stats.record_failure(
            fire.started.elapsed().as_millis() as u64,
            error.to_string(),
            fire.inputs,
            is_manual,
        );
    }
}

/// Writes one `reactor_firings` row to the store on each fire.
///
/// A failure of the store logs a warning, but never stops the traversal in
/// process. The watchdog of state write failures in `persist_reactor_state`
/// finds a store that continues to fail.
///
/// The function does nothing when the reactor has no store or no tenant (as
/// test reactors). Under a `DefaultRunner`, the scheduler has the DAL of the
/// runner. A reactor with no tenant writes under the tenant of the runner
/// (CLOACINA-T-1224).
async fn write_reactor_firing(
    dal: &Option<crate::reactor::state_store::StateHandle>,
    tenant_id: &Option<String>,
    reactor_name: &str,
    snapshot: &cloacina_computation_graph::InputCache,
    source_factories: &SourceFactories,
) {
    let Some(dal) = dal else { return };
    let Some(tenant) = tenant_id else { return };
    if reactor_name.is_empty() {
        return;
    }

    let payload = match crate::reactor::firing_payload::encode(snapshot, source_factories) {
        Ok(b) => Some(b),
        Err(e) => {
            tracing::warn!(
                reactor = reactor_name,
                "failed to bincode-serialize firing payload: {}",
                e
            );
            None
        }
    };

    if let Err(e) = dal.insert_firing(reactor_name, tenant, payload).await {
        tracing::warn!(
            reactor = reactor_name,
            tenant = tenant.as_str(),
            "failed to write reactor_firings row: {}",
            e
        );
        return;
    }

    metrics::counter!(
        "cloacina_reactor_firings_total",
        "graph" => reactor_name.to_string(),
        "reactor" => reactor_name.to_string(),
    )
    .increment(1);
}

/// The limit of the watchdog of state write failures. A reactor whose state
/// write fails this many times in a row goes to `ReactorHealth::Degraded`.
const PERSIST_FAILURE_DEGRADE_THRESHOLD: u32 = 5;

/// Writes the state of the reactor to the store. A failure goes to the log,
/// and the call goes on. Gives false when the state is not in the store. With
/// no store or no graph name, there is nothing to write, and it gives true.
///
/// `persist_streak` counts the failures in a row. After
/// `PERSIST_FAILURE_DEGRADE_THRESHOLD` failures in a row, the reactor goes to
/// `ReactorHealth::Degraded`. The next successful write sets the count back to
/// zero, and the reactor reports `Live` again. So operators see write problems
/// on `/v1/health/graphs/{name}`, with no need to read the logs.
// Cognitive complexity 47 (limit 25), 12 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn persist_reactor_state(
    dal: &Option<crate::reactor::state_store::StateHandle>,
    graph_name: &str,
    cache: &Arc<RwLock<InputCache>>,
    dirty: &Arc<RwLock<DirtyFlags>>,
    seq_queue: Option<&SeqQueue>,
    persist_streak: &Arc<std::sync::atomic::AtomicU32>,
    health: &Option<watch::Sender<ReactorHealth>>,
) -> bool {
    let dal = match dal {
        Some(d) if !graph_name.is_empty() => d,
        _ => return true,
    };
    let mut complete = true;

    let cache_snapshot = cache.read().await;
    let dirty_snapshot = dirty.read().await;

    // The cache and the queue in the store's format: JSON for the database,
    // bytes for a graph runner's checkpoint (CLOACINA-T-1327).
    let format = dal.reactor_state_format();
    let cache_bytes = match format.encode(cache_snapshot.entries_raw()) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(graph = %graph_name, "cache serialization failed: {}", e);
            record_reactor_persist_failure(graph_name, "cache_serialize", persist_streak, health);
            return false;
        }
    };

    let dirty_bytes = match serde_json::to_vec(&dirty_snapshot.stored()) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(graph = %graph_name, "dirty flags serialization failed: {}", e);
            record_reactor_persist_failure(graph_name, "dirty_serialize", persist_streak, health);
            return false;
        }
    };

    let seq_bytes = if let Some(q) = seq_queue {
        let queue = q.read().await;
        if queue.is_empty() {
            None
        } else {
            match format.encode(&*queue) {
                Ok(b) => Some(b),
                Err(e) => {
                    tracing::warn!(graph = %graph_name, "sequential queue serialization failed: {}", e);
                    record_reactor_persist_failure(
                        graph_name,
                        "seq_serialize",
                        persist_streak,
                        health,
                    );
                    complete = false;
                    None
                }
            }
        }
    } else {
        None
    };

    if let Err(e) = dal
        .save_reactor_state(graph_name, cache_bytes, dirty_bytes, seq_bytes)
        .await
    {
        tracing::warn!(graph = %graph_name, "reactor state persistence failed: {}", e);
        record_reactor_persist_failure(graph_name, "save", persist_streak, health);
        return false;
    }

    // Success path — reset streak and recover health if we'd previously
    // degraded due to persist trouble.
    let prev = persist_streak.swap(0, std::sync::atomic::Ordering::Relaxed);
    if prev >= PERSIST_FAILURE_DEGRADE_THRESHOLD
        && let Some(tx) = health
    {
        tracing::info!(graph = %graph_name, "persist recovered after {} failures", prev);
        let _ = tx.send(ReactorHealth::Live);
    }
    complete
}

/// Adds one to the counter of state write failures of a reactor, and to its
/// count of failures in a row. When that count gets to
/// [`PERSIST_FAILURE_DEGRADE_THRESHOLD`], the reactor goes to `Degraded`. The
/// label `kind ∈ {cache_serialize, dirty_serialize, seq_serialize, save}`
/// names the branch of [`persist_reactor_state`] that failed.
fn record_reactor_persist_failure(
    graph_name: &str,
    kind: &'static str,
    persist_streak: &Arc<std::sync::atomic::AtomicU32>,
    health: &Option<watch::Sender<ReactorHealth>>,
) {
    metrics::counter!(
        "cloacina_reactor_persist_failures_total",
        "graph" => graph_name.to_string(),
        "reactor" => graph_name.to_string(),
        "kind" => kind,
    )
    .increment(1);
    let streak = persist_streak.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if streak == PERSIST_FAILURE_DEGRADE_THRESHOLD
        && let Some(tx) = health
    {
        tracing::warn!(
            graph = %graph_name,
            streak,
            "persist failure streak hit threshold — downgrading reactor to Degraded"
        );
        let _ = tx.send(ReactorHealth::Degraded {
            disconnected: vec!["persist".to_string()],
        });
    }
}

#[cfg(test)]
pub(crate) mod tests;
