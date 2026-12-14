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

use super::types::{GraphResult, InputCache, SourceName};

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
        healthy: Vec<String>,
        waiting: Vec<String>,
    },
    /// All accumulators are healthy, and the reactor reads its criteria.
    Live,
    /// The reactor was live, and an accumulator disconnected. The reactor
    /// runs on with old data. A reactor whose state writes failed many times
    /// in a row also shows this state, with `"persist"` in `disconnected`.
    Degraded { disconnected: Vec<String> },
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
pub fn reactor_health_channel() -> (watch::Sender<ReactorHealth>, watch::Receiver<ReactorHealth>) {
    watch::channel(ReactorHealth::Starting)
}

/// The reaction criteria: when to fire the graph.
///
/// This is the SAME type as [`cloacina_computation_graph::ReactionMode`], on
/// the authoring side. Before, two enums had the same variants and a `From`
/// between them. Now one type remains (BREAKING). To migrate, replace a
/// `ReactionCriteria::from(mode)` or `.into()` call with the value itself. A
/// match on `WhenAny` or `WhenAll` does not change.
pub use cloacina_computation_graph::ReactionMode as ReactionCriteria;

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
pub struct DirtyFlags {
    pub(crate) flags: HashMap<SourceName, bool>,
    /// The flags started from a source list, and track only those sources
    /// (CLOACINA-T-1189).
    tracked: bool,
}

impl DirtyFlags {
    pub fn new() -> Self {
        Self {
            flags: HashMap::new(),
            tracked: false,
        }
    }

    /// Makes dirty flags for the expected source names, all false at first.
    ///
    /// `WhenAll` needs this. `all_set()` then gives false until each expected
    /// source has sent a value, not only the sources seen so far. The flags
    /// track only these sources (CLOACINA-T-1189). `set` ignores another
    /// source, so a source that the criteria do not name never decides a
    /// fire.
    pub fn with_sources(sources: &[SourceName]) -> Self {
        let mut flags = HashMap::new();
        for source in sources {
            flags.insert(source.clone(), false);
        }
        Self {
            flags,
            tracked: true,
        }
    }

    pub fn set(&mut self, source: SourceName, dirty: bool) {
        if self.tracked && !self.flags.contains_key(&source) {
            return;
        }
        self.flags.insert(source, dirty);
    }

    pub fn any_set(&self) -> bool {
        self.flags.values().any(|&v| v)
    }

    pub fn all_set(&self) -> bool {
        !self.flags.is_empty() && self.flags.values().all(|&v| v)
    }

    pub fn clear_all(&mut self) {
        for v in self.flags.values_mut() {
            *v = false;
        }
    }
}

impl Default for DirtyFlags {
    fn default() -> Self {
        Self::new()
    }
}

/// The signals that the receiver sends to the executor.
#[derive(Debug, Clone, Copy)]
pub enum StrategySignal {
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
pub const PERSIST_BARRIER_SOURCE: &str = "\u{0}cloacina.persist-barrier";

/// The waiters of the persist barriers of a reactor, oldest first.
pub type PersistBarriers = Arc<std::sync::Mutex<VecDeque<tokio::sync::oneshot::Sender<()>>>>;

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
/// `Reactor::handle()` gives it, before the call of `run()`.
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
    /// scheduler adds one before it sends a barrier on the boundary channel.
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

/// A hook that decides when a [`Reactor`] fires.
///
/// Give it to a reactor with [`with_evaluator`](Reactor::with_evaluator).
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
/// fires a computation graph. At start, [`Reactor::run`] restores the cache,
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
pub struct Reactor {
    /// The compiled graph function that a fire calls.
    graph: CompiledGraphFn,
    /// The reaction criteria.
    criteria: ReactionCriteria,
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
    /// The graph name: the key of the state in the store.
    graph_name: String,
    /// The store of the state of the reactor, and of its firings. `None`
    /// when the reactor has no store, for example in embedded use.
    store: Option<super::state_store::StateHandle>,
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
        watch::Receiver<super::accumulator::AccumulatorHealth>,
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
}

impl Reactor {
    pub fn new(
        graph: CompiledGraphFn,
        criteria: ReactionCriteria,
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
        }
    }

    /// Caps the queue of a `sequential` reactor at `max_bytes` of values
    /// (CLOACINA-T-1327). At the cap, the reactor takes no boundary from its
    /// accumulators until the queue is shorter. 0 (the default) means no
    /// cap.
    pub fn with_queue_limit(mut self, max_bytes: u64) -> Self {
        self.queue_max_bytes = max_bytes;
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
    pub fn with_graph_name(mut self, name: String) -> Self {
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
    pub fn with_state_store(mut self, store: super::state_store::StateHandle) -> Self {
        self.store = Some(store);
        self
    }

    /// Sets the tenant scope of the firings of the reactor.
    pub fn with_tenant_id(mut self, tenant_id: Option<String>) -> Self {
        self.tenant_id = tenant_id;
        self
    }

    /// Sets the tenant of the `reactor_firings` rows when the reactor has no
    /// tenant (CLOACINA-T-1224).
    pub fn with_firing_tenant(mut self, tenant: Option<String>) -> Self {
        self.firing_tenant = tenant;
        self
    }

    /// Sets the channel on which the reactor reports its health.
    pub fn with_health(mut self, health: watch::Sender<ReactorHealth>) -> Self {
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
    pub fn with_criteria_sources(mut self, sources: Vec<SourceName>) -> Self {
        self.criteria_sources = sources;
        self
    }

    /// Sets the health receivers of the accumulators, to wait at start and to
    /// detect the degraded state.
    pub fn with_accumulator_health(
        mut self,
        rxs: Vec<(
            String,
            watch::Receiver<super::accumulator::AccumulatorHealth>,
        )>,
    ) -> Self {
        self.accumulator_health_rxs = rxs;
        self
    }

    /// Gives a handle to the shared state of this reactor.
    ///
    /// Call it before `run()`. The WebSocket handlers use the handle for the
    /// GetState, Pause and Resume operations.
    pub fn handle(&self) -> ReactorHandle {
        ReactorHandle {
            cache: self.cache.clone(),
            paused: self.paused.clone(),
            stats: self.stats.clone(),
            barriers: self.barriers.clone(),
        }
    }

    /// Runs the reactor. It starts the receiver task, and runs the executor
    /// on the current task until shutdown.
    pub async fn run(mut self) {
        // Compute the bounded `strategy` metric label once per run. Mapping
        // collapses the two-axis (criteria × input_strategy) design into the
        // three values documented for `cloacina_reactor_fires_total`:
        // Sequential ⇒ "sequential", Latest+WhenAny ⇒ "when_any",
        // Latest+WhenAll ⇒ "when_all".
        let strategy_label: &'static str = match (&self.input_strategy, &self.criteria) {
            (InputStrategy::Sequential, _) => "sequential",
            (InputStrategy::Latest, ReactionCriteria::WhenAny) => "when_any",
            (InputStrategy::Latest, ReactionCriteria::WhenAll) => "when_all",
        };

        // Report starting health
        if let Some(ref health) = self.health {
            let _ = health.send(ReactorHealth::Starting);
        }

        // Load cache from DAL if available (instant recovery). Dirty flags
        // and the sequential queue are restored too (CLOACINA-T-0915): they
        // were persisted before every drain precisely so a crash mid-drain
        // doesn't lose items, but the restore path used to discard both —
        // making Sequential's no-loss promise and WhenAll's accumulated
        // dirty state per-process-lifetime only.
        let cache = self.cache.clone();
        let mut restored_values = false;
        let mut restored_dirty: Option<HashMap<SourceName, bool>> = None;
        let mut restored_seq: Option<VecDeque<(SourceName, Vec<u8>)>> = None;
        if let Some(ref store) = self.store
            && !self.graph_name.is_empty()
        {
            let format = store.reactor_state_format();
            match store.load_reactor_state(&self.graph_name).await {
                Ok(Some((cache_data, dirty_data, seq_data))) => {
                    // Restore cache — deserialize the entries map
                    if let Ok(entries) = format.decode::<HashMap<SourceName, Vec<u8>>>(&cache_data)
                    {
                        let mut c = cache.write().await;
                        restored_values = !entries.is_empty();
                        for (source, bytes) in entries {
                            c.update(source, bytes);
                        }
                        tracing::info!(graph = %self.graph_name, "reactor cache restored from DAL");
                    }
                    match serde_json::from_slice::<HashMap<SourceName, bool>>(&dirty_data) {
                        Ok(flags) => restored_dirty = Some(flags),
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
                                restored_seq = Some(q);
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::warn!(graph = %self.graph_name, "persisted sequential queue unreadable (starting empty): {}", e);
                            }
                        }
                    }
                }
                Ok(None) => {
                    tracing::debug!(graph = %self.graph_name, "no persisted reactor state found");
                }
                Err(e) => {
                    tracing::warn!(graph = %self.graph_name, "failed to load reactor state: {}", e);
                }
            }
        }

        let dirty = {
            // CLOACINA-T-1189: the flags track the sources the criteria read.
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
            if let Some(restored) = restored_dirty {
                // Overlay restored flags. When an expected-source list exists,
                // only overlay sources still expected — a stale flag for a
                // de-scoped source must not poison `all_set()`.
                for (source, set) in restored {
                    if tracked_sources.is_empty() || flags.flags.contains_key(&source) {
                        flags.set(source, set);
                    }
                }
            }
            Arc::new(RwLock::new(flags))
        };

        // Startup gating — wait for all accumulators to become healthy before going Live
        if !self.accumulator_health_rxs.is_empty() {
            use super::accumulator::AccumulatorHealth;

            let all_names: Vec<String> = self
                .accumulator_health_rxs
                .iter()
                .map(|(n, _)| n.clone())
                .collect();
            let mut healthy_set: std::collections::HashSet<String> =
                std::collections::HashSet::new();

            // Report Warming
            if let Some(ref health) = self.health {
                let _ = health.send(ReactorHealth::Warming {
                    healthy: vec![],
                    waiting: all_names.clone(),
                });
            }

            let mut shutdown_gate = self.shutdown.clone();

            // Wait until all accumulators are healthy or shutdown fires
            'gating: loop {
                // Check current state of all receivers
                for (name, rx) in &self.accumulator_health_rxs {
                    let h = rx.borrow().clone();
                    match h {
                        AccumulatorHealth::Live | AccumulatorHealth::SocketOnly => {
                            healthy_set.insert(name.clone());
                        }
                        _ => {}
                    }
                }

                if healthy_set.len() >= all_names.len() {
                    break 'gating;
                }

                // Wait for any health change or shutdown
                tokio::select! {
                    _ = shutdown_gate.changed() => {
                        tracing::debug!(graph = %self.graph_name, "shutdown during startup gating");
                        return;
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {
                        // Poll again — watch receivers update in place
                    }
                }

                // Update Warming status
                if let Some(ref health) = self.health {
                    let waiting: Vec<String> = all_names
                        .iter()
                        .filter(|n| !healthy_set.contains(*n))
                        .cloned()
                        .collect();
                    let _ = health.send(ReactorHealth::Warming {
                        healthy: healthy_set.iter().cloned().collect(),
                        waiting,
                    });
                }
            }
        }

        // All accumulators healthy — go Live
        if let Some(ref health) = self.health {
            let _ = health.send(ReactorHealth::Live);
        }

        // Spawn degraded-mode monitor — watches accumulator health and toggles
        // between Live and Degraded based on accumulator disconnections.
        let _degraded_monitor = if let Some(ref health) = self.health {
            let health_tx = health.clone();
            let acc_rxs = std::mem::take(&mut self.accumulator_health_rxs);
            let mut shutdown_mon = self.shutdown.clone();
            let graph_name = self.graph_name.clone();
            Some(tokio::spawn(async move {
                use super::accumulator::AccumulatorHealth;
                if acc_rxs.is_empty() {
                    // No accumulators to monitor — just wait for shutdown
                    let _ = shutdown_mon.changed().await;
                    return;
                }
                loop {
                    tokio::select! {
                        _ = shutdown_mon.changed() => break,
                        _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                            let disconnected: Vec<String> = acc_rxs
                                .iter()
                                .filter(|(_, rx)| {
                                    matches!(*rx.borrow(), AccumulatorHealth::Disconnected)
                                })
                                .map(|(name, _)| name.clone())
                                .collect();

                            if disconnected.is_empty() {
                                // All healthy — ensure we're Live (not Degraded)
                                if matches!(&*health_tx.borrow(), ReactorHealth::Degraded { .. }) {
                                    tracing::info!(graph = %graph_name, "all accumulators recovered — back to Live");
                                    let _ = health_tx.send(ReactorHealth::Live);
                                }
                            } else {
                                // Some disconnected — enter/stay Degraded
                                if !matches!(&*health_tx.borrow(), ReactorHealth::Degraded { .. }) {
                                    tracing::warn!(graph = %graph_name, ?disconnected, "accumulator(s) disconnected — entering Degraded mode");
                                }
                                let _ = health_tx.send(ReactorHealth::Degraded { disconnected });
                            }
                        }
                    }
                }
            }))
        } else {
            None
        };

        let paused = self.paused.clone();
        let input_strategy = self.input_strategy.clone();

        // Sequential queue — only used when InputStrategy::Sequential
        // Seed with any queue restored from the last checkpoint (CLOACINA-T-0915):
        // items persisted before a crash mid-drain resume from here.
        let restored_seq = restored_seq.unwrap_or_default();
        // CLOACINA-T-1327: the cap is for the queue of a `sequential` reactor.
        let room = Arc::new(QueueRoom::new(
            match self.input_strategy {
                InputStrategy::Sequential => self.queue_max_bytes,
                InputStrategy::Latest => 0,
            },
            restored_seq.iter().map(|(_, bytes)| bytes.len()).sum(),
        ));
        let seq_queue: SeqQueue = Arc::new(RwLock::new(restored_seq));

        let (strategy_tx, mut strategy_rx) = mpsc::channel::<StrategySignal>(64);
        // CLOACINA-T-1320: a `latest` reactor whose store asks for it fires
        // once with what it restored. The dirty flags are cleared before a
        // firing, so a firing that was cut off left no mark to fire from.
        if restored_values
            && matches!(self.input_strategy, InputStrategy::Latest)
            && self.store.as_ref().is_some_and(|s| s.fire_after_restore())
        {
            let _ = strategy_tx.try_send(StrategySignal::RestoredFire);
        }

        // Per-source last-arrival timestamps for `cloacina_reactor_cache_age_seconds`.
        // Shared between receiver and executor so both tasks can refresh the
        // gauge — receiver on every boundary, executor before each fire.
        let last_received_at: Arc<RwLock<HashMap<SourceName, std::time::Instant>>> =
            Arc::new(RwLock::new(HashMap::new()));

        // Spawn receiver task
        let cache_recv = cache.clone();
        let dirty_recv = dirty.clone();
        let seq_queue_recv = seq_queue.clone();
        let input_strategy_recv = input_strategy.clone();
        let mut shutdown_recv = self.shutdown.clone();
        let mut accumulator_rx = self.accumulator_rx;
        let mut manual_rx = self.manual_rx;
        let strategy_tx_recv = strategy_tx.clone();
        let last_received_recv = last_received_at.clone();
        let graph_name_recv = self.graph_name.clone();
        // Consecutive persist failures — drives the COLLIERY-I-0107 / CLOACINA-T-0590
        // watchdog that flips the reactor to `Degraded` after 5 in a row.
        let persist_streak = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let store_recv = self.store.clone();
        let barriers_recv = self.barriers.clone();
        let persist_streak_recv = persist_streak.clone();
        let health_recv = self.health.clone();
        let room_recv = room.clone();

        let receiver_handle = tokio::spawn(async move {
            // CLOACINA-T-1327: a boundary that found the queue at its cap.
            // While one is held, no other is taken from the accumulators.
            let mut held: Option<(SourceName, Vec<u8>)> = None;
            loop {
                if held
                    .as_ref()
                    .is_some_and(|(_, bytes)| room_recv.fits(bytes.len()))
                    && let Some((source, bytes)) = held.take()
                {
                    room_recv.push(&seq_queue_recv, source, bytes).await;
                    let _ = strategy_tx_recv
                        .send(StrategySignal::BoundaryReceived)
                        .await;
                }
                tokio::select! {
                    () = room_recv.freed.notified(), if held.is_some() => {}
                    () = tokio::time::sleep(QUEUE_FULL_NUDGE), if held.is_some() => {
                        let _ = strategy_tx_recv.try_send(StrategySignal::BoundaryReceived);
                    }
                    Some((source, bytes)) = accumulator_rx.recv(), if held.is_none() => {
                        // CLOACINA-T-1320: a persist barrier. Every boundary
                        // sent before it was taken above; the state is
                        // persisted with them, and the waiter is answered.
                        if source.as_str() == PERSIST_BARRIER_SOURCE {
                            persist_reactor_state(
                                &store_recv, &graph_name_recv, &cache_recv, &dirty_recv,
                                Some(&seq_queue_recv),
                                &persist_streak_recv, &health_recv,
                            ).await;
                            let waiter = barriers_recv
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .pop_front();
                            if let Some(waiter) = waiter {
                                let _ = waiter.send(());
                            }
                            continue;
                        }
                        // Record arrival timestamp + refresh `cache_age_seconds`
                        // for every known source. Refreshing all sources on
                        // every arrival is how silent sources show staleness
                        // in dashboards without needing a separate periodic
                        // ticker.
                        let now = std::time::Instant::now();
                        {
                            let mut map = last_received_recv.write().await;
                            map.insert(source.clone(), now);
                            for (src, ts) in map.iter() {
                                let age = now.saturating_duration_since(*ts).as_secs_f64();
                                metrics::gauge!(
                                    "cloacina_reactor_cache_age_seconds",
                                    "graph" => graph_name_recv.clone(),
                                    "reactor" => graph_name_recv.clone(),
                                    "source" => src.as_str().to_string(),
                                )
                                .set(age);
                            }
                        }
                        match input_strategy_recv {
                            InputStrategy::Latest => {
                                cache_recv.write().await.update(source.clone(), bytes);
                                dirty_recv.write().await.set(source, true);
                            }
                            InputStrategy::Sequential => {
                                // Queue the boundary — don't update cache yet
                                if !room_recv.fits(bytes.len()) {
                                    tracing::debug!(
                                        graph = %graph_name_recv,
                                        "the sequential queue is at its cap: no boundary is taken until it is shorter"
                                    );
                                    held = Some((source, bytes));
                                    continue;
                                }
                                room_recv.push(&seq_queue_recv, source, bytes).await;
                            }
                        }
                        let _ = strategy_tx_recv.send(StrategySignal::BoundaryReceived).await;
                    }
                    Some(cmd) = manual_rx.recv() => {
                        match cmd {
                            ManualCommand::ForceFire => {
                                let _ = strategy_tx_recv.send(StrategySignal::ForceFire).await;
                            }
                            ManualCommand::FireWith(new_cache) => {
                                cache_recv.write().await.replace_all(new_cache);
                                let _ = strategy_tx_recv.send(StrategySignal::ForceFire).await;
                            }
                        }
                    }
                    _ = shutdown_recv.changed() => {
                        tracing::debug!("reactor receiver shutting down");
                        break;
                    }
                }
            }
        });

        // Executor runs on current task
        let cache_exec = cache.clone();
        let dirty_exec = dirty.clone();
        let seq_queue_exec = seq_queue.clone();
        let mut shutdown_exec = self.shutdown.clone();
        let graph = self.graph.clone();
        let criteria = self.criteria;
        let dal_exec = self.store.clone();
        let firing_tenant_exec = self.tenant_id.clone().or(self.firing_tenant.clone());
        let graph_name_exec = self.graph_name.clone();
        // Shared with the ReactorHandle so the scheduler/API can report live
        // fire counts + last-fire time (WS-10).
        let fire_counter = self.stats.clone();
        let health_exec = self.health.clone();
        // CLOACINA-T-0828: when set, replaces the WhenAny/WhenAll criteria with
        // an external firing decision (a WASM reactor `evaluate`), under Latest
        // and, since CLOACINA-T-1257, Sequential.
        let evaluator = self.evaluator.clone();

        loop {
            tokio::select! {
                Some(signal) = strategy_rx.recv() => {
                    // CLOACINA-T-0776: a ForceFire signal is only sent for a manual
                    // operator command (force_fire/fire_with), so the resulting
                    // fire is a manual intervention.
                    let is_manual = matches!(signal, StrategySignal::ForceFire);
                    match input_strategy {
                        InputStrategy::Latest => {
                            let should_run = match signal {
                                StrategySignal::BoundaryReceived => {
                                    // CLOACINA-T-0828: a plugged-in evaluator (e.g. a
                                    // WASM reactor `evaluate`) decides firing when
                                    // present; otherwise the dirty-flag criteria do.
                                    if let Some(ref ev) = evaluator {
                                        let snap = cache_exec.read().await.snapshot();
                                        ev.should_fire(&snap).await
                                    } else {
                                        let d = dirty_exec.read().await;
                                        match &criteria {
                                            ReactionCriteria::WhenAny => d.any_set(),
                                            ReactionCriteria::WhenAll => d.all_set(),
                                        }
                                    }
                                }
                                StrategySignal::ForceFire | StrategySignal::RestoredFire => true,
                            };

                            if should_run && !paused.load(Ordering::SeqCst) {
                                let snapshot = cache_exec.read().await.snapshot();
                                dirty_exec.write().await.clear_all();
                                let fire_started = std::time::Instant::now();
                                write_reactor_firing(
                                    &dal_exec, &firing_tenant_exec, &graph_name_exec, &snapshot,
                                ).await;
                                // CLOACINA-T-0775: capture the triggering inputs before
                                // the snapshot is moved into the graph call.
                                let fire_inputs = capture_fire_inputs(&snapshot);
                                let result = graph(snapshot).await;
                                metrics::counter!(
                                    "cloacina_reactor_fires_total",
                                    "graph" => graph_name_exec.clone(),
                                    "reactor" => graph_name_exec.clone(),
                                    "strategy" => strategy_label,
                                )
                                .increment(1);
                                metrics::histogram!(
                                    "cloacina_reactor_fire_duration_seconds",
                                    "graph" => graph_name_exec.clone(),
                                    "reactor" => graph_name_exec.clone(),
                                )
                                .record(fire_started.elapsed().as_secs_f64());
                                match &result {
                                    GraphResult::Completed { outputs_json, .. } => {
                                        let fires = fire_counter.record_fire(
                                            fire_started.elapsed().as_millis() as u64,
                                            fire_inputs,
                                            outputs_json.clone(),
                                            is_manual,
                                        );
                                        tracing::info!(graph = %graph_name_exec, fires, "graph execution completed");
                                        persist_reactor_state(
                                            &dal_exec, &graph_name_exec, &cache_exec, &dirty_exec, None,
                                            &persist_streak, &health_exec,
                                        ).await;
                                    }
                                    GraphResult::Error(e) => {
                                        fire_counter.record_failure(
                                            fire_started.elapsed().as_millis() as u64,
                                            e.to_string(),
                                            fire_inputs,
                                            is_manual,
                                        );
                                        tracing::error!(graph = %graph_name_exec, "graph execution failed: {}", e);
                                    }
                                }
                            }
                        }
                        InputStrategy::Sequential => {
                            if paused.load(Ordering::SeqCst) {
                                continue;
                            }
                            // Persist queue BEFORE draining so crash mid-drain doesn't lose items
                            persist_reactor_state(
                                &dal_exec, &graph_name_exec, &cache_exec, &dirty_exec,
                                Some(&seq_queue_exec),
                                &persist_streak, &health_exec,
                            ).await;
                            // Drain the queue in order. CLOACINA-T-1225: each
                            // boundary updates the cache and marks its source;
                            // the graph runs when the criteria are met, as on
                            // the Latest path. CLOACINA-T-1257: an evaluator,
                            // when present, decides in place of the criteria,
                            // once per boundary. A manual force fire runs each
                            // queued boundary, criteria and evaluator not read.
                            let mut absorbed = false;
                            loop {
                                // The boundary stays at the front of the
                                // queue until it is done with: a persist
                                // while its firing runs (a runner's
                                // checkpoint barrier) still has it, so a
                                // crash in the firing runs it again and
                                // does not lose it (CLOACINA-T-1320).
                                let item = seq_queue_exec.read().await.front().cloned();
                                match item {
                                    Some((source, bytes)) => {
                                        cache_exec.write().await.update(source.clone(), bytes);
                                        let criteria_met = {
                                            let mut d = dirty_exec.write().await;
                                            d.set(source, true);
                                            match &criteria {
                                                ReactionCriteria::WhenAny => d.any_set(),
                                                ReactionCriteria::WhenAll => d.all_set(),
                                            }
                                        };
                                        let should_run = if is_manual {
                                            true
                                        } else if let Some(ref ev) = evaluator {
                                            let snap = cache_exec.read().await.snapshot();
                                            ev.should_fire(&snap).await
                                        } else {
                                            criteria_met
                                        };
                                        if !should_run {
                                            absorbed = true;
                                            room.pop(&seq_queue_exec).await;
                                            continue;
                                        }
                                        absorbed = false;
                                        let snapshot = cache_exec.read().await.snapshot();
                                        dirty_exec.write().await.clear_all();
                                        let fire_started = std::time::Instant::now();
                                        write_reactor_firing(
                                            &dal_exec, &firing_tenant_exec, &graph_name_exec, &snapshot,
                                        ).await;
                                        // CLOACINA-T-0775: capture inputs before the move.
                                        let fire_inputs = capture_fire_inputs(&snapshot);
                                        let result = graph(snapshot).await;
                                        metrics::counter!(
                                            "cloacina_reactor_fires_total",
                                            "graph" => graph_name_exec.clone(),
                                            "reactor" => graph_name_exec.clone(),
                                            "strategy" => strategy_label,
                                        )
                                        .increment(1);
                                        metrics::histogram!(
                                            "cloacina_reactor_fire_duration_seconds",
                                            "graph" => graph_name_exec.clone(),
                                            "reactor" => graph_name_exec.clone(),
                                        )
                                        .record(fire_started.elapsed().as_secs_f64());
                                        // The firing is over: the boundary
                                        // leaves the queue.
                                        room.pop(&seq_queue_exec).await;
                                        match &result {
                                            GraphResult::Completed { outputs_json, .. } => {
                                                let fires = fire_counter.record_fire(
                                                    fire_started.elapsed().as_millis() as u64,
                                                    fire_inputs,
                                                    outputs_json.clone(),
                                                    is_manual,
                                                );
                                                tracing::info!(graph = %graph_name_exec, fires, "graph execution completed");
                                                persist_reactor_state(
                                                    &dal_exec, &graph_name_exec, &cache_exec,
                                                    &dirty_exec, Some(&seq_queue_exec),
                                                    &persist_streak, &health_exec,
                                                ).await;
                                            }
                                            GraphResult::Error(e) => {
                                                fire_counter.record_failure(
                                                    fire_started.elapsed().as_millis() as u64,
                                                    e.to_string(),
                                                    fire_inputs,
                                                    is_manual,
                                                );
                                                tracing::error!("graph execution failed: {}", e);
                                            }
                                        }
                                    }
                                    None => break,
                                }
                            }
                            // Boundaries taken into the cache with no run since:
                            // save the cache, the flags and the empty queue.
                            if absorbed {
                                persist_reactor_state(
                                    &dal_exec, &graph_name_exec, &cache_exec,
                                    &dirty_exec, Some(&seq_queue_exec),
                                    &persist_streak, &health_exec,
                                ).await;
                            }
                        }
                    }
                }
                _ = shutdown_exec.changed() => {
                    tracing::debug!("reactor executor shutting down");
                    // Final persist on orderly shutdown
                    persist_reactor_state(
                        &dal_exec, &graph_name_exec, &cache_exec, &dirty_exec,
                        Some(&seq_queue_exec),
                        &persist_streak, &health_exec,
                    ).await;
                    break;
                }
            }
        }

        // Wait for receiver to finish
        let _ = receiver_handle.await;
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
    dal: &Option<super::state_store::StateHandle>,
    tenant_id: &Option<String>,
    reactor_name: &str,
    snapshot: &cloacina_computation_graph::InputCache,
) {
    let Some(dal) = dal else { return };
    let Some(tenant) = tenant_id else { return };
    if reactor_name.is_empty() {
        return;
    }

    // Serialize boundary cache as a stable map keyed by source name string —
    // matches what subscribers will deserialize as their input context.
    let entries: std::collections::HashMap<String, Vec<u8>> = snapshot
        .entries_raw()
        .iter()
        .map(|(name, bytes)| (name.as_str().to_string(), bytes.clone()))
        .collect();
    let payload = match bincode::serialize(&entries) {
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
/// and the call goes on.
///
/// `persist_streak` counts the failures in a row. After
/// `PERSIST_FAILURE_DEGRADE_THRESHOLD` failures in a row, the reactor goes to
/// `ReactorHealth::Degraded`. The next successful write sets the count back to
/// zero, and the reactor reports `Live` again. So operators see write problems
/// on `/v1/health/graphs/{name}`, with no need to read the logs.
async fn persist_reactor_state(
    dal: &Option<super::state_store::StateHandle>,
    graph_name: &str,
    cache: &Arc<RwLock<InputCache>>,
    dirty: &Arc<RwLock<DirtyFlags>>,
    seq_queue: Option<&SeqQueue>,
    persist_streak: &Arc<std::sync::atomic::AtomicU32>,
    health: &Option<watch::Sender<ReactorHealth>>,
) {
    let dal = match dal {
        Some(d) if !graph_name.is_empty() => d,
        _ => return,
    };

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
            return;
        }
    };

    let dirty_bytes = match serde_json::to_vec(&dirty_snapshot.flags) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(graph = %graph_name, "dirty flags serialization failed: {}", e);
            record_reactor_persist_failure(graph_name, "dirty_serialize", persist_streak, health);
            return;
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
        return;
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
mod tests {
    /// The fire log must show BOTH wire shapes of a boundary. A passthrough
    /// frame is bincode(Vec<u8>) of raw event JSON. A state window is
    /// bincode(Vec<Value>) of the limited history. Before, a state window
    /// failed each decode branch and showed as `null`.
    #[test]
    fn capture_fire_inputs_decodes_state_windows_and_passthrough() {
        let mut cache = cloacina_computation_graph::InputCache::new();

        // Passthrough shape: raw JSON bytes wrapped as bincode(Vec<u8>).
        let event = br#"{"value": 42.0}"#.to_vec();
        cache.update(
            cloacina_computation_graph::SourceName::new("passthrough_src"),
            bincode::serialize(&event).unwrap(),
        );

        // State-window shape (CLOACINA-T-0842): the window ships as JSON-array
        // bytes in the SAME bincode(Vec<u8>) wrapper passthrough uses — the
        // old bincode(Vec<Value>) encoding was write-only (Value can't
        // deserialize from bincode) and rendered null everywhere.
        let window = vec![
            serde_json::json!({"value": 1.0}),
            serde_json::json!({"value": 2.0}),
        ];
        cache.update(
            cloacina_computation_graph::SourceName::new("state_src"),
            bincode::serialize(&serde_json::to_vec(&window).unwrap()).unwrap(),
        );

        let inputs = super::capture_fire_inputs(&cache);

        assert_eq!(
            inputs["passthrough_src"],
            serde_json::json!({"value": 42.0}),
            "passthrough frame must decode to the raw event"
        );
        assert_eq!(
            inputs["state_src"],
            serde_json::json!([{"value": 1.0}, {"value": 2.0}]),
            "state window must decode to the JSON array, not null"
        );
    }

    use super::*;

    #[test]
    fn test_dirty_flags_when_any() {
        let mut flags = DirtyFlags::new();
        assert!(!flags.any_set());

        flags.set(SourceName::new("alpha"), true);
        assert!(flags.any_set());

        flags.set(SourceName::new("beta"), false);
        assert!(flags.any_set()); // alpha still dirty
    }

    #[test]
    fn test_dirty_flags_when_all() {
        let mut flags = DirtyFlags::new();
        flags.set(SourceName::new("alpha"), true);
        flags.set(SourceName::new("beta"), false);
        assert!(!flags.all_set());

        flags.set(SourceName::new("beta"), true);
        assert!(flags.all_set());
    }

    #[test]
    fn test_dirty_flags_clear_all() {
        let mut flags = DirtyFlags::new();
        flags.set(SourceName::new("alpha"), true);
        flags.set(SourceName::new("beta"), true);
        assert!(flags.all_set());

        flags.clear_all();
        assert!(!flags.any_set());
    }

    #[test]
    fn test_dirty_flags_empty_all_set() {
        let flags = DirtyFlags::new();
        // Empty flags: all_set should be false (no sources registered)
        assert!(!flags.all_set());
    }

    /// CLOACINA-T-1189: flags made from a source list track only those
    /// sources.
    #[test]
    fn test_dirty_flags_seeded_ignore_other_sources() {
        let mut flags = DirtyFlags::with_sources(&[SourceName::new("alpha")]);
        flags.set(SourceName::new("beta"), true);
        assert!(!flags.any_set(), "beta is not tracked");
        flags.set(SourceName::new("alpha"), true);
        assert!(flags.all_set());
    }

    #[tokio::test]
    async fn test_reactor_fires_on_boundary() {
        let (acc_tx, acc_rx) = mpsc::channel(10);
        let (_manual_tx, manual_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        // Track how many times the graph fires
        let fire_count = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let fire_count_inner = fire_count.clone();

        let graph: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
            let fc = fire_count_inner.clone();
            Box::pin(async move {
                fc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                GraphResult::completed(vec![])
            })
        });

        let reactor = Reactor::new(
            graph,
            ReactionCriteria::WhenAny,
            InputStrategy::Latest,
            acc_rx,
            manual_rx,
            shutdown_rx,
        );

        let handle = tokio::spawn(reactor.run());

        // Push a boundary
        let bytes = super::super::types::serialize(&42u32).unwrap();
        acc_tx
            .send((SourceName::new("alpha"), bytes))
            .await
            .unwrap();

        // Give it a moment to process
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        assert_eq!(fire_count.load(std::sync::atomic::Ordering::SeqCst), 1);

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    #[tokio::test]
    async fn test_reactor_manual_force_fire() {
        let (_acc_tx, acc_rx) = mpsc::channel(10);
        let (manual_tx, manual_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let fire_count = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let fire_count_inner = fire_count.clone();

        let graph: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
            let fc = fire_count_inner.clone();
            Box::pin(async move {
                fc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                GraphResult::completed(vec![])
            })
        });

        let reactor = Reactor::new(
            graph,
            ReactionCriteria::WhenAny,
            InputStrategy::Latest,
            acc_rx,
            manual_rx,
            shutdown_rx,
        );

        let handle = tokio::spawn(reactor.run());

        // Force fire without any boundaries
        manual_tx.send(ManualCommand::ForceFire).await.unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        assert_eq!(fire_count.load(std::sync::atomic::Ordering::SeqCst), 1);

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    #[tokio::test]
    async fn test_reactor_cache_snapshot_isolation() {
        let (acc_tx, acc_rx) = mpsc::channel(10);
        let (_manual_tx, manual_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let captured_cache = Arc::new(tokio::sync::Mutex::new(None));
        let captured_inner = captured_cache.clone();

        let graph: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let ci = captured_inner.clone();
            Box::pin(async move {
                // Store the snapshot we received
                *ci.lock().await = Some(cache);
                GraphResult::completed(vec![])
            })
        });

        let reactor = Reactor::new(
            graph,
            ReactionCriteria::WhenAny,
            InputStrategy::Latest,
            acc_rx,
            manual_rx,
            shutdown_rx,
        );

        let handle = tokio::spawn(reactor.run());

        // Push boundary with value 1
        acc_tx
            .send((
                SourceName::new("alpha"),
                super::super::types::serialize(&1u32).unwrap(),
            ))
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Verify the graph received the correct value
        let snapshot = captured_cache.lock().await;
        assert!(snapshot.is_some());
        let cache = snapshot.as_ref().unwrap();
        let val: u32 = cache.get("alpha").unwrap().unwrap();
        assert_eq!(val, 1);

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// The `(a, b)` values each run of the reactor saw.
    type SeenRuns = Arc<tokio::sync::Mutex<Vec<(Option<u32>, Option<u32>)>>>;

    /// A `sequential` reactor with `when_all(a, b)`. It records the `(a, b)`
    /// values that each run sees.
    fn sequential_when_all_reactor(
        acc_rx: mpsc::Receiver<(SourceName, Vec<u8>)>,
        manual_rx: mpsc::Receiver<ManualCommand>,
        shutdown_rx: watch::Receiver<bool>,
    ) -> (Reactor, SeenRuns) {
        let runs = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let runs_inner = runs.clone();
        let graph: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let runs = runs_inner.clone();
            Box::pin(async move {
                let a = cache.get::<u32>("a").and_then(|r| r.ok());
                let b = cache.get::<u32>("b").and_then(|r| r.ok());
                runs.lock().await.push((a, b));
                GraphResult::completed(vec![])
            })
        });
        let reactor = Reactor::new(
            graph,
            ReactionCriteria::WhenAll,
            InputStrategy::Sequential,
            acc_rx,
            manual_rx,
            shutdown_rx,
        )
        .with_criteria_sources(vec![SourceName::new("a"), SourceName::new("b")]);
        (reactor, runs)
    }

    async fn send_u32(tx: &mpsc::Sender<(SourceName, Vec<u8>)>, source: &str, value: u32) {
        tx.send((
            SourceName::new(source),
            super::super::types::serialize(&value).unwrap(),
        ))
        .await
        .unwrap();
    }

    /// CLOACINA-T-1225: under `sequential`, `when_all(a, b)` waits for both
    /// sources. A boundary of `a` alone runs nothing.
    #[tokio::test]
    async fn test_sequential_when_all_waits_for_each_source() {
        let (acc_tx, acc_rx) = mpsc::channel(10);
        let (_manual_tx, manual_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (reactor, runs) = sequential_when_all_reactor(acc_rx, manual_rx, shutdown_rx);
        let handle = tokio::spawn(reactor.run());

        send_u32(&acc_tx, "a", 1).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            runs.lock().await.is_empty(),
            "when_all(a, b) must not run on a alone"
        );

        send_u32(&acc_tx, "b", 10).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(*runs.lock().await, vec![(Some(1), Some(10))]);

        // The flags clear after the run: b again alone runs nothing.
        send_u32(&acc_tx, "b", 11).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(runs.lock().await.len(), 1);

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// CLOACINA-T-1225: boundaries update the cache in order. With the queue
    /// `a1 a2 b1`, one run sees `a2, b1` (`a1` gets no run of its own).
    #[tokio::test]
    async fn test_sequential_when_all_runs_once_with_latest_of_each() {
        let (acc_tx, acc_rx) = mpsc::channel(10);
        let (_manual_tx, manual_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (reactor, runs) = sequential_when_all_reactor(acc_rx, manual_rx, shutdown_rx);
        let handle = tokio::spawn(reactor.run());

        send_u32(&acc_tx, "a", 1).await;
        send_u32(&acc_tx, "a", 2).await;
        send_u32(&acc_tx, "b", 10).await;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(*runs.lock().await, vec![(Some(2), Some(10))]);

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// Fires when the `a` in the cache is at least the gate.
    struct GateDecider {
        gate: u32,
    }

    #[async_trait::async_trait]
    impl ReactorFireDecider for GateDecider {
        async fn should_fire(&self, snapshot: &InputCache) -> bool {
            snapshot
                .get::<u32>("a")
                .and_then(|r| r.ok())
                .is_some_and(|a| a >= self.gate)
        }
    }

    /// CLOACINA-T-1257: under `sequential`, an evaluator decides each run, as
    /// on the `latest` path. The reactor does not read the criteria (here
    /// `WhenAny`).
    #[tokio::test]
    async fn test_sequential_runs_only_when_the_evaluator_says_so() {
        let (acc_tx, acc_rx) = mpsc::channel(10);
        let (_manual_tx, manual_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let runs = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let runs_inner = runs.clone();
        let graph: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let runs = runs_inner.clone();
            Box::pin(async move {
                runs.lock()
                    .await
                    .push(cache.get::<u32>("a").and_then(|r| r.ok()));
                GraphResult::completed(vec![])
            })
        });
        let reactor = Reactor::new(
            graph,
            ReactionCriteria::WhenAny,
            InputStrategy::Sequential,
            acc_rx,
            manual_rx,
            shutdown_rx,
        )
        .with_evaluator(Arc::new(GateDecider { gate: 5 }));
        let handle = tokio::spawn(reactor.run());

        // Below the gate: the evaluator holds, nothing runs.
        send_u32(&acc_tx, "a", 1).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(runs.lock().await.is_empty(), "the evaluator held");

        // In one queue: 2 holds, 7 runs, 3 holds, 9 runs. The cache is
        // updated in order, so each run sees its own boundary.
        send_u32(&acc_tx, "a", 2).await;
        send_u32(&acc_tx, "a", 7).await;
        send_u32(&acc_tx, "a", 3).await;
        send_u32(&acc_tx, "a", 9).await;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(*runs.lock().await, vec![Some(7), Some(9)]);

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// A graph that records the first byte of the value of `a` at each run,
    /// and runs only with a permit of `gate`.
    fn gated_graph(
        gate: Arc<tokio::sync::Semaphore>,
    ) -> (CompiledGraphFn, Arc<std::sync::Mutex<Vec<u8>>>) {
        let runs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let runs_inner = runs.clone();
        let graph: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let runs = runs_inner.clone();
            let gate = gate.clone();
            Box::pin(async move {
                let first = cache.entries_raw()[&SourceName::new("a")][0];
                runs.lock().unwrap().push(first);
                gate.acquire().await.unwrap().forget();
                GraphResult::completed(vec![])
            })
        });
        (graph, runs)
    }

    /// CLOACINA-T-1327: at the cap of its queue, a `sequential` reactor takes
    /// no boundary. So the boundary channel fills and the sender waits. When
    /// the queue is shorter, the reactor takes them all, in order.
    #[tokio::test]
    async fn test_sequential_queue_at_its_cap_takes_no_boundary_and_drops_none() {
        let (acc_tx, acc_rx) = mpsc::channel(2);
        let (_manual_tx, manual_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let (graph, runs) = gated_graph(gate.clone());
        // Each value is 4 bytes: the queue holds two.
        let reactor = Reactor::new(
            graph,
            ReactionCriteria::WhenAny,
            InputStrategy::Sequential,
            acc_rx,
            manual_rx,
            shutdown_rx,
        )
        .with_queue_limit(8);
        let handle = tokio::spawn(reactor.run());

        // 1 is in its firing and still in the queue, 2 is queued, 3 is held
        // by the receiver, 4 and 5 fill the channel.
        for n in 1..=5u8 {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                acc_tx.send((SourceName::new("a"), vec![n; 4])),
            )
            .await
            .expect("the reactor and its channel take five values")
            .unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(
            matches!(
                acc_tx.try_send((SourceName::new("a"), vec![6; 4])),
                Err(mpsc::error::TrySendError::Full(_))
            ),
            "at the cap the reactor takes no boundary from the channel"
        );
        assert_eq!(*runs.lock().unwrap(), vec![1]);

        // The firings run: the queue gets shorter and every value is taken.
        gate.add_permits(100);
        acc_tx
            .send((SourceName::new("a"), vec![6; 4]))
            .await
            .unwrap();
        for _ in 0..100 {
            if runs.lock().unwrap().len() == 6 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(*runs.lock().unwrap(), vec![1, 2, 3, 4, 5, 6]);

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// With no cap the reactor takes every boundary into its queue while a
    /// firing runs.
    #[tokio::test]
    async fn test_sequential_queue_with_no_cap_takes_every_boundary() {
        let (acc_tx, acc_rx) = mpsc::channel(2);
        let (_manual_tx, manual_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let (graph, runs) = gated_graph(gate.clone());
        let reactor = Reactor::new(
            graph,
            ReactionCriteria::WhenAny,
            InputStrategy::Sequential,
            acc_rx,
            manual_rx,
            shutdown_rx,
        );
        let handle = tokio::spawn(reactor.run());
        for n in 1..=20u8 {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                acc_tx.send((SourceName::new("a"), vec![n; 4])),
            )
            .await
            .expect("the reactor takes each value")
            .unwrap();
        }
        assert_eq!(*runs.lock().unwrap(), vec![1]);
        shutdown_tx.send(true).unwrap();
        gate.add_permits(100);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// CLOACINA-T-1327: in the store of a graph runner, the cache holds each
    /// value as its bytes. A reactor that starts from the store reads it.
    #[tokio::test]
    async fn test_a_runners_store_keeps_the_cache_as_bytes() {
        use super::super::state_store::{MemoryStateStore, StateStore};
        let store = MemoryStateStore::new();
        let value = vec![200u8; 1000];

        let start = |store: Arc<MemoryStateStore>| {
            let (acc_tx, acc_rx) = mpsc::channel(10);
            let (manual_tx, manual_rx) = mpsc::channel(10);
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let seen = Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
            let seen_inner = seen.clone();
            let graph: CompiledGraphFn = Arc::new(move |cache: InputCache| {
                let seen = seen_inner.clone();
                Box::pin(async move {
                    seen.lock()
                        .unwrap()
                        .push(cache.entries_raw()[&SourceName::new("a")].clone());
                    GraphResult::completed(vec![])
                })
            });
            let reactor = Reactor::new(
                graph,
                ReactionCriteria::WhenAny,
                InputStrategy::Latest,
                acc_rx,
                manual_rx,
                shutdown_rx,
            )
            .with_graph_name("rx".to_string())
            .with_state_store(store.into());
            (
                tokio::spawn(reactor.run()),
                acc_tx,
                manual_tx,
                shutdown_tx,
                seen,
            )
        };
        async fn wait_for_one(seen: &Arc<std::sync::Mutex<Vec<Vec<u8>>>>) {
            for _ in 0..100 {
                if !seen.lock().unwrap().is_empty() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("the graph did not run");
        }

        let (handle, acc_tx, _manual_tx, shutdown_tx, seen) = start(store.clone());
        acc_tx
            .send((SourceName::new("a"), value.clone()))
            .await
            .unwrap();
        wait_for_one(&seen).await;
        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;

        let (cache, _, _) = store.load_reactor_state("rx").await.unwrap().unwrap();
        assert!(
            cache.len() < 1050,
            "1000 bytes of value are stored in {} bytes",
            cache.len()
        );
        let entries: HashMap<SourceName, Vec<u8>> = bincode::deserialize(&cache).unwrap();
        assert_eq!(entries[&SourceName::new("a")], value);

        // A reactor that starts from the store fires with the restored value.
        let (handle, _acc_tx, _manual_tx, shutdown_tx, seen) = start(store.clone());
        wait_for_one(&seen).await;
        assert_eq!(seen.lock().unwrap()[0], value);
        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
    }

    /// CLOACINA-T-1400: a snapshot that a reader takes while the reactor
    /// fires never lists a fire that its counts do not include. Before, the
    /// report of the worker read the count first and the list after. A fire
    /// went into the list before the count, and one report showed a manual
    /// fire with the old count.
    #[test]
    fn a_snapshot_counts_each_fire_it_lists() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // Fewer than the ring holds, so the list has every fire.
        const FIRES: usize = super::FIRE_LOG_CAP - 50;
        for round in 0..40 {
            let stats = std::sync::Arc::new(super::ReactorStats::default());
            let done = std::sync::Arc::new(AtomicBool::new(false));
            let writer = {
                let (stats, done) = (stats.clone(), done.clone());
                std::thread::spawn(move || {
                    for i in 0..FIRES {
                        if i % 5 == 0 {
                            stats.record_failure(1, "failed".into(), Default::default(), false);
                        } else {
                            stats.record_fire(1, Default::default(), Vec::new(), i % 2 == 0);
                        }
                    }
                    done.store(true, Ordering::SeqCst);
                })
            };
            loop {
                let finished = done.load(Ordering::SeqCst);
                let snapshot = stats.snapshot(super::FIRE_LOG_CAP);
                let ok = snapshot.recent.iter().filter(|f| f.ok).count() as u64;
                let failed = snapshot.recent.len() as u64 - ok;
                assert_eq!(
                    (snapshot.fires, snapshot.failures),
                    (ok, failed),
                    "round {round}: the counts and the list of one snapshot differ"
                );
                assert_eq!(
                    snapshot.last_fire_unix_ms,
                    snapshot.recent.first().map(|f| f.fired_at_ms),
                    "round {round}: the time of the last fire is not that of the newest fire"
                );
                if finished {
                    break;
                }
            }
            writer.join().unwrap();
            assert_eq!(stats.fires() + stats.failures(), FIRES as u64);
        }
    }

    /// CLOACINA-T-1400: a fire is in the count as soon as it is in the list.
    /// This is also true for a reader that takes the list first and the count
    /// after (two requests of the health API).
    #[test]
    fn a_listed_fire_is_counted_at_once() {
        let stats = super::ReactorStats::default();
        assert_eq!(
            stats.record_fire(3, Default::default(), Vec::new(), true),
            1
        );
        stats.record_failure(4, "failed".into(), Default::default(), false);
        assert_eq!(
            stats.record_fire(5, Default::default(), Vec::new(), false),
            2
        );
        let snapshot = stats.snapshot(2);
        assert_eq!((snapshot.fires, snapshot.failures), (2, 1));
        assert_eq!(snapshot.recent.len(), 2, "the limit holds");
        assert_eq!(snapshot.recent[0].duration_ms, 5, "newest first");
        assert_eq!(snapshot.last_fire_unix_ms, stats.last_fire_unix_ms());
        assert_eq!(stats.recent_fires(10).len(), 3);
    }

    // CLOACINA-T-1441: the tests below fix the behaviour of `Reactor::run`
    // before its split into steps.

    const WAIT: std::time::Duration = std::time::Duration::from_millis(150);

    /// The first byte of the value of `a` at each run, or 0 when the cache
    /// has no `a`.
    type ByteRuns = Arc<std::sync::Mutex<Vec<u8>>>;

    /// A graph that records the first byte of `a` at each run. A first byte
    /// of 0xFF makes the run fail.
    fn byte_graph() -> (CompiledGraphFn, ByteRuns) {
        let runs: ByteRuns = Arc::new(std::sync::Mutex::new(Vec::new()));
        let runs_inner = runs.clone();
        let graph: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let runs = runs_inner.clone();
            Box::pin(async move {
                let first = cache
                    .entries_raw()
                    .get(&SourceName::new("a"))
                    .and_then(|v| v.first().copied())
                    .unwrap_or(0);
                runs.lock().unwrap().push(first);
                if first == 0xFF {
                    GraphResult::error(cloacina_computation_graph::GraphError::Execution(
                        "fails on purpose".into(),
                    ))
                } else {
                    GraphResult::completed(vec![])
                }
            })
        });
        (graph, runs)
    }

    /// The channels of one reactor under test.
    struct Rig {
        acc_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        manual_tx: mpsc::Sender<ManualCommand>,
        shutdown_tx: watch::Sender<bool>,
    }

    fn rig_reactor(
        graph: CompiledGraphFn,
        criteria: ReactionCriteria,
        strategy: InputStrategy,
    ) -> (Reactor, Rig) {
        let (acc_tx, acc_rx) = mpsc::channel(10);
        let (manual_tx, manual_rx) = mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let reactor = Reactor::new(graph, criteria, strategy, acc_rx, manual_rx, shutdown_rx);
        (
            reactor,
            Rig {
                acc_tx,
                manual_tx,
                shutdown_tx,
            },
        )
    }

    async fn stop(rig: &Rig, handle: tokio::task::JoinHandle<()>) {
        rig.shutdown_tx.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), handle)
            .await
            .expect("run ends after shutdown")
            .unwrap();
    }

    /// A store that records each state write and each firing row. Its state
    /// writes fail while `fail` is on.
    #[derive(Default)]
    struct RecordingStore {
        fail: AtomicBool,
        saves: std::sync::Mutex<Vec<super::super::state_store::ReactorStateRow>>,
        firings: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl RecordingStore {
        fn save_count(&self) -> usize {
            self.saves.lock().unwrap().len()
        }

        /// The cache and the queue of the last state write.
        fn last_save(&self) -> (HashMap<SourceName, Vec<u8>>, Option<SeqItems>) {
            let saves = self.saves.lock().unwrap();
            let (cache, _, seq) = saves.last().expect("one state write").clone();
            (
                serde_json::from_slice(&cache).unwrap(),
                seq.map(|q| serde_json::from_slice(&q).unwrap()),
            )
        }
    }

    type SeqItems = VecDeque<(SourceName, Vec<u8>)>;

    #[async_trait::async_trait]
    impl super::super::state_store::StateStore for RecordingStore {
        async fn save_checkpoint(&self, _: &str, _: &str, _: Vec<u8>) -> Result<(), String> {
            Ok(())
        }
        async fn load_checkpoint(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(None)
        }
        async fn save_boundary(&self, _: &str, _: &str, _: Vec<u8>, _: i64) -> Result<(), String> {
            Ok(())
        }
        async fn save_state_buffer(
            &self,
            _: &str,
            _: &str,
            _: Vec<u8>,
            _: i32,
        ) -> Result<(), String> {
            Ok(())
        }
        async fn load_state_buffer(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Option<(Vec<u8>, i32)>, String> {
            Ok(None)
        }
        async fn save_reactor_state(
            &self,
            _: &str,
            cache: Vec<u8>,
            dirty: Vec<u8>,
            seq: Option<Vec<u8>>,
        ) -> Result<(), String> {
            if self.fail.load(Ordering::SeqCst) {
                return Err("the store fails on purpose".into());
            }
            self.saves.lock().unwrap().push((cache, dirty, seq));
            Ok(())
        }
        async fn load_reactor_state(
            &self,
            _: &str,
        ) -> Result<Option<super::super::state_store::ReactorStateRow>, String> {
            Ok(None)
        }
        async fn insert_firing(
            &self,
            reactor: &str,
            tenant: &str,
            _: Option<Vec<u8>>,
        ) -> Result<(), String> {
            self.firings
                .lock()
                .unwrap()
                .push((reactor.to_string(), tenant.to_string()));
            Ok(())
        }
    }

    fn store_handle(store: &Arc<RecordingStore>) -> super::super::state_store::StateHandle {
        super::super::state_store::StateHandle::new(store.clone())
    }

    /// A paused `latest` reactor fires on no boundary and on no manual
    /// command. After resume, the next boundary fires.
    #[tokio::test]
    async fn a_paused_latest_reactor_fires_only_after_resume() {
        let (graph, runs) = byte_graph();
        let (reactor, rig) = rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Latest);
        let handle_r = reactor.handle();
        handle_r.pause();
        let handle = tokio::spawn(reactor.run());

        rig.acc_tx
            .send((SourceName::new("a"), vec![1]))
            .await
            .unwrap();
        rig.manual_tx.send(ManualCommand::ForceFire).await.unwrap();
        tokio::time::sleep(WAIT).await;
        assert!(
            runs.lock().unwrap().is_empty(),
            "a paused reactor fires nothing"
        );

        handle_r.resume();
        rig.acc_tx
            .send((SourceName::new("a"), vec![2]))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert_eq!(*runs.lock().unwrap(), vec![2]);
        stop(&rig, handle).await;
    }

    /// A paused `sequential` reactor keeps its queue. After resume, the next
    /// signal drains the queue in order.
    #[tokio::test]
    async fn a_paused_sequential_reactor_keeps_its_queue_until_resume() {
        let (graph, runs) = byte_graph();
        let (reactor, rig) =
            rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Sequential);
        let handle_r = reactor.handle();
        handle_r.pause();
        let handle = tokio::spawn(reactor.run());

        rig.acc_tx
            .send((SourceName::new("a"), vec![1]))
            .await
            .unwrap();
        rig.acc_tx
            .send((SourceName::new("a"), vec![2]))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert!(runs.lock().unwrap().is_empty());

        handle_r.resume();
        rig.acc_tx
            .send((SourceName::new("a"), vec![3]))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert_eq!(*runs.lock().unwrap(), vec![1, 2, 3]);
        stop(&rig, handle).await;
    }

    /// `FireWith` replaces the cache and fires with it.
    #[tokio::test]
    async fn fire_with_replaces_the_cache_and_fires() {
        let (graph, runs) = byte_graph();
        let (reactor, rig) = rig_reactor(graph, ReactionCriteria::WhenAll, InputStrategy::Latest);
        // `when_all(a, b)`: the boundary of `b` alone does not fire.
        let reactor =
            reactor.with_expected_sources(vec![SourceName::new("a"), SourceName::new("b")]);
        let handle_r = reactor.handle();
        let handle = tokio::spawn(reactor.run());

        rig.acc_tx
            .send((SourceName::new("b"), vec![9]))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert!(runs.lock().unwrap().is_empty());
        let mut cache = InputCache::new();
        cache.update(SourceName::new("a"), vec![7]);
        rig.manual_tx
            .send(ManualCommand::FireWith(cache))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert_eq!(*runs.lock().unwrap(), vec![7]);
        let state = handle_r.get_state().await;
        assert!(state.contains_key("a"));
        assert!(
            !state.contains_key("b"),
            "FireWith replaces the whole cache"
        );
        let (fires, _) = handle_r.stats();
        assert_eq!(fires, 1);
        assert!(handle_r.stats.snapshot(1).recent[0].manual);
        stop(&rig, handle).await;
    }

    /// Under `latest`, an evaluator decides each fire on a boundary. A manual
    /// force fire does not ask it.
    #[tokio::test]
    async fn a_latest_evaluator_decides_and_a_force_fire_overrides_it() {
        let (graph, runs) = byte_graph();
        let (reactor, rig) = rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Latest);
        let reactor = reactor.with_evaluator(Arc::new(GateDecider { gate: 5 }));
        let handle = tokio::spawn(reactor.run());

        send_u32(&rig.acc_tx, "a", 1).await;
        tokio::time::sleep(WAIT).await;
        assert!(runs.lock().unwrap().is_empty(), "the evaluator held");

        send_u32(&rig.acc_tx, "a", 7).await;
        tokio::time::sleep(WAIT).await;
        assert_eq!(runs.lock().unwrap().len(), 1);

        send_u32(&rig.acc_tx, "a", 2).await;
        tokio::time::sleep(WAIT).await;
        assert_eq!(runs.lock().unwrap().len(), 1, "the evaluator held");
        rig.manual_tx.send(ManualCommand::ForceFire).await.unwrap();
        tokio::time::sleep(WAIT).await;
        assert_eq!(runs.lock().unwrap().len(), 2, "a force fire runs");
        stop(&rig, handle).await;
    }

    /// Under `sequential`, a manual force fire runs the queued boundaries.
    /// With an empty queue it runs nothing.
    #[tokio::test]
    async fn a_sequential_force_fire_with_an_empty_queue_runs_nothing() {
        let (graph, runs) = byte_graph();
        let (reactor, rig) =
            rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Sequential);
        let handle = tokio::spawn(reactor.run());
        rig.manual_tx.send(ManualCommand::ForceFire).await.unwrap();
        tokio::time::sleep(WAIT).await;
        assert!(runs.lock().unwrap().is_empty());
        stop(&rig, handle).await;
    }

    /// A fire writes a firing row under the tenant. A successful fire stores
    /// the state. A failed fire adds one to the failure counter and stores
    /// nothing.
    #[tokio::test]
    async fn a_fire_writes_a_firing_row_and_only_success_stores_state() {
        let store = Arc::new(RecordingStore::default());
        let (graph, runs) = byte_graph();
        let (reactor, rig) = rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Latest);
        let reactor = reactor
            .with_graph_name("g".to_string())
            .with_state_store(store_handle(&store))
            .with_firing_tenant(Some("t".to_string()));
        let handle_r = reactor.handle();
        let handle = tokio::spawn(reactor.run());

        rig.acc_tx
            .send((SourceName::new("a"), vec![0xFF]))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert_eq!(*runs.lock().unwrap(), vec![0xFF]);
        assert_eq!(store.save_count(), 0, "a failed fire stores no state");
        assert_eq!(handle_r.stats.failures(), 1);
        assert_eq!(handle_r.stats.fires(), 0);

        rig.acc_tx
            .send((SourceName::new("a"), vec![1]))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert_eq!(store.save_count(), 1, "a successful fire stores the state");
        assert_eq!(handle_r.stats.fires(), 1);
        assert_eq!(
            *store.firings.lock().unwrap(),
            vec![
                ("g".to_string(), "t".to_string()),
                ("g".to_string(), "t".to_string())
            ]
        );
        stop(&rig, handle).await;
        assert_eq!(store.save_count(), 2, "shutdown stores the state");
    }

    /// Five failed state writes in a row put the reactor in `Degraded`. The
    /// next successful write puts it back in `Live`.
    #[tokio::test]
    async fn failed_state_writes_degrade_the_reactor_until_one_succeeds() {
        let store = Arc::new(RecordingStore::default());
        store.fail.store(true, Ordering::SeqCst);
        let (graph, _runs) = byte_graph();
        let (health_tx, health_rx) = reactor_health_channel();
        let (reactor, rig) = rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Latest);
        let reactor = reactor
            .with_graph_name("g".to_string())
            .with_state_store(store_handle(&store))
            .with_health(health_tx);
        let handle = tokio::spawn(reactor.run());

        for n in 1..=4u8 {
            rig.acc_tx
                .send((SourceName::new("a"), vec![n]))
                .await
                .unwrap();
            tokio::time::sleep(WAIT).await;
        }
        assert_eq!(*health_rx.borrow(), ReactorHealth::Live);
        rig.acc_tx
            .send((SourceName::new("a"), vec![5]))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert_eq!(
            *health_rx.borrow(),
            ReactorHealth::Degraded {
                disconnected: vec!["persist".to_string()]
            }
        );

        store.fail.store(false, Ordering::SeqCst);
        rig.acc_tx
            .send((SourceName::new("a"), vec![6]))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert_eq!(*health_rx.borrow(), ReactorHealth::Live);
        stop(&rig, handle).await;
    }

    /// A persist barrier stores the state with each boundary sent before it,
    /// and answers the oldest waiter. It fires nothing.
    #[tokio::test]
    async fn a_persist_barrier_stores_the_state_and_answers_its_waiter() {
        let store = Arc::new(RecordingStore::default());
        let (graph, runs) = byte_graph();
        let (reactor, rig) =
            rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Sequential);
        let reactor = reactor
            .with_graph_name("g".to_string())
            .with_state_store(store_handle(&store));
        let handle_r = reactor.handle();
        // Paused: the boundary stays in the queue, and no fire stores state.
        handle_r.pause();
        let handle = tokio::spawn(reactor.run());

        let (waiter_tx, waiter_rx) = tokio::sync::oneshot::channel();
        handle_r.barriers.lock().unwrap().push_back(waiter_tx);
        rig.acc_tx
            .send((SourceName::new("a"), vec![4]))
            .await
            .unwrap();
        rig.acc_tx
            .send((SourceName::new(PERSIST_BARRIER_SOURCE), Vec::new()))
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter_rx)
            .await
            .expect("the barrier answers its waiter")
            .unwrap();

        assert_eq!(store.save_count(), 1);
        let (_, seq) = store.last_save();
        assert_eq!(
            seq.expect("the queue is stored"),
            VecDeque::from(vec![(SourceName::new("a"), vec![4])])
        );
        assert!(runs.lock().unwrap().is_empty());
        stop(&rig, handle).await;
    }

    /// The reactor waits in `Warming` until each accumulator is healthy, then
    /// goes `Live`. A disconnected accumulator puts it in `Degraded`; its
    /// return puts it back in `Live`.
    #[tokio::test]
    async fn the_reactor_follows_the_health_of_its_accumulators() {
        use super::super::accumulator::AccumulatorHealth;
        let (acc_health_tx, acc_health_rx) = watch::channel(AccumulatorHealth::Starting);
        let (graph, _runs) = byte_graph();
        let (health_tx, mut health_rx) = reactor_health_channel();
        let (reactor, rig) = rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Latest);
        let reactor = reactor
            .with_health(health_tx)
            .with_accumulator_health(vec![("x".to_string(), acc_health_rx)]);
        let handle = tokio::spawn(reactor.run());

        tokio::time::sleep(WAIT).await;
        assert!(matches!(
            &*health_rx.borrow(),
            ReactorHealth::Warming { waiting, .. } if waiting == &vec!["x".to_string()]
        ));

        acc_health_tx.send(AccumulatorHealth::Live).unwrap();
        let wait_for = |want: ReactorHealth, rx: &mut watch::Receiver<ReactorHealth>| {
            let mut rx = rx.clone();
            async move {
                tokio::time::timeout(
                    std::time::Duration::from_secs(4),
                    rx.wait_for(|h| *h == want),
                )
                .await
                .expect("the health changes")
                .unwrap();
            }
        };
        wait_for(ReactorHealth::Live, &mut health_rx).await;

        acc_health_tx.send(AccumulatorHealth::Disconnected).unwrap();
        wait_for(
            ReactorHealth::Degraded {
                disconnected: vec!["x".to_string()],
            },
            &mut health_rx,
        )
        .await;

        acc_health_tx.send(AccumulatorHealth::Live).unwrap();
        wait_for(ReactorHealth::Live, &mut health_rx).await;
        stop(&rig, handle).await;
    }

    /// A shutdown while the reactor waits for its accumulators ends `run`.
    /// The graph never runs.
    #[tokio::test]
    async fn a_shutdown_while_warming_ends_run() {
        use super::super::accumulator::AccumulatorHealth;
        let (_acc_health_tx, acc_health_rx) = watch::channel(AccumulatorHealth::Connecting);
        let (graph, runs) = byte_graph();
        let (reactor, rig) = rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Latest);
        let reactor = reactor.with_accumulator_health(vec![("x".to_string(), acc_health_rx)]);
        let handle = tokio::spawn(reactor.run());
        rig.manual_tx.send(ManualCommand::ForceFire).await.unwrap();
        tokio::time::sleep(WAIT).await;
        stop(&rig, handle).await;
        assert!(runs.lock().unwrap().is_empty());
    }

    /// At shutdown, a `sequential` reactor stores its cache and its queue.
    #[tokio::test]
    async fn shutdown_stores_the_sequential_queue() {
        let store = Arc::new(RecordingStore::default());
        let (graph, _runs) = byte_graph();
        let (reactor, rig) =
            rig_reactor(graph, ReactionCriteria::WhenAny, InputStrategy::Sequential);
        let reactor = reactor
            .with_graph_name("g".to_string())
            .with_state_store(store_handle(&store));
        let handle_r = reactor.handle();
        handle_r.pause();
        let handle = tokio::spawn(reactor.run());
        rig.acc_tx
            .send((SourceName::new("a"), vec![8]))
            .await
            .unwrap();
        tokio::time::sleep(WAIT).await;
        assert_eq!(store.save_count(), 0);
        stop(&rig, handle).await;
        assert_eq!(store.save_count(), 1);
        let (cache, seq) = store.last_save();
        assert!(cache.is_empty(), "a queued boundary is not in the cache");
        assert_eq!(
            seq.unwrap(),
            VecDeque::from(vec![(SourceName::new("a"), vec![8])])
        );
    }
}
