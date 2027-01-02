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

//! Where a reactor and its accumulators keep their state (CLOACINA-T-1318,
//! CLOACINA-A-0024).
//!
//! In a daemon, in embedded use and in a server that runs reactors itself,
//! the store is the database (`DalStateStore`). A graph runner on an agent
//! has no database. Its store is [`MemoryStateStore`]. The runner sends all of
//! it to the server as one checkpoint ([`StateSnapshot`]). So the server
//! always stores the reactor and its accumulators together.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::dal::unified::DAL;

/// The state of one reactor: the cache, the dirty flags and the sequential
/// queue.
pub(crate) type ReactorStateRow = (Vec<u8>, Vec<u8>, Option<Vec<u8>>);

/// How a store keeps the cache and the sequential queue of a reactor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactorStateFormat {
    /// JSON text, each value a list of numbers: the rows of the database.
    Json,
    /// Bincode, each value as its bytes (CLOACINA-T-1327): the checkpoint of
    /// a graph runner, which has a size limit.
    Bytes,
}

impl ReactorStateFormat {
    /// Encodes `value` in this format.
    ///
    /// # Errors
    /// Returns the text of the serializer error when `value` does not encode.
    pub fn encode<T: Serialize>(self, value: &T) -> Result<Vec<u8>, String> {
        match self {
            Self::Json => serde_json::to_vec(value).map_err(|e| e.to_string()),
            Self::Bytes => bincode::serialize(value).map_err(|e| e.to_string()),
        }
    }

    /// Decodes a value from `bytes` in this format.
    ///
    /// # Errors
    /// Returns the text of the deserializer error when `bytes` does not decode to `T`.
    pub fn decode<T: serde::de::DeserializeOwned>(self, bytes: &[u8]) -> Result<T, String> {
        match self {
            Self::Json => serde_json::from_slice(bytes).map_err(|e| e.to_string()),
            Self::Bytes => bincode::deserialize(bytes).map_err(|e| e.to_string()),
        }
    }
}

/// The state of a reactor and its accumulators, by the name of the reactor
/// (`graph`) and of the accumulator.
#[async_trait]
pub trait StateStore: Send + Sync + 'static {
    /// Saves the checkpoint bytes of an accumulator of `graph`.
    async fn save_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
    ) -> Result<(), String>;

    /// Loads the checkpoint bytes of an accumulator of `graph`, or `None` if it has none.
    async fn load_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<Vec<u8>>, String>;

    /// Saves the last boundary of an accumulator, with its sequence number.
    async fn save_boundary(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        sequence_number: i64,
    ) -> Result<(), String>;

    /// Saves the state buffer of an accumulator, with its capacity.
    async fn save_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        capacity: i32,
    ) -> Result<(), String>;

    /// Loads the state buffer of an accumulator and its capacity, or `None` if it has none.
    async fn load_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<(Vec<u8>, i32)>, String>;

    /// Saves the cache, the dirty flags and the sequential queue of the reactor `graph`.
    async fn save_reactor_state(
        &self,
        graph: &str,
        cache: Vec<u8>,
        dirty: Vec<u8>,
        sequential_queue: Option<Vec<u8>>,
    ) -> Result<(), String>;

    /// Loads the saved state of the reactor `graph`, or `None` if it has none.
    async fn load_reactor_state(&self, graph: &str) -> Result<Option<ReactorStateRow>, String>;

    /// An accumulator has taken one event from its socket channel all the
    /// way (CLOACINA-T-1320). It processed the event, sent its boundary (if
    /// any) to the reactor, and saved its own state. A graph runner counts
    /// these calls, to know which injected events a checkpoint covers. A
    /// database store does nothing.
    fn event_consumed(&self, graph: &str, accumulator: &str) {
        let _ = (graph, accumulator);
    }

    /// An accumulator has taken `taken` events of its stream source all the
    /// way (CLOACINA-T-1323). `ack` tells the source what the host stored.
    ///
    /// With a database store, the accumulator calls this when the stored state
    /// of the reactor has the boundaries of the events (CLOACINA-T-1794). So
    /// the store tells the source at once. The store of a graph runner keeps
    /// the count until the server stores a checkpoint that covers it.
    fn source_event_consumed(
        &self,
        graph: &str,
        accumulator: &str,
        taken: u64,
        ack: &Arc<dyn crate::accumulator::SourceAck>,
    ) {
        let _ = (graph, accumulator);
        ack.durable(taken);
    }

    /// How the reactor encodes the cache and the queue it saves here.
    fn reactor_state_format(&self) -> ReactorStateFormat {
        ReactorStateFormat::Json
    }

    /// Whether the host stores what an accumulator took only at a later
    /// checkpoint (CLOACINA-T-1381). The store of a graph runner says yes. An
    /// event is safe when the server stores a checkpoint that covers it. A
    /// database store says no: the reactor writes its state to it for the
    /// events that it takes. The host refuses a stream source that commits by itself
    /// (`commit = "auto"`) with a store that says yes.
    fn stores_at_a_checkpoint(&self) -> bool {
        false
    }

    /// Whether a `latest` reactor that starts from state in this store fires
    /// once with the restored values (CLOACINA-T-1320). The store of a graph
    /// runner says yes. There, a reactor starts again after a crash or a move
    /// to another agent. A firing that the crash or the move cut off then runs
    /// again. A database store says no: a daemon that starts fires nothing by
    /// itself.
    fn fire_after_restore(&self) -> bool {
        false
    }

    /// Records one firing of `reactor`, for the workflows of the tenant that
    /// subscribe to it.
    async fn insert_firing(
        &self,
        reactor: &str,
        tenant: &str,
        payload: Option<Vec<u8>>,
    ) -> Result<(), String>;
}

/// A shared [`StateStore`].
#[derive(Clone)]
pub struct StateHandle(Arc<dyn StateStore>);

impl StateHandle {
    /// Wraps a store as a shared handle.
    pub fn new(store: Arc<dyn StateStore>) -> Self {
        Self(store)
    }
}

impl std::ops::Deref for StateHandle {
    type Target = dyn StateStore;
    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

impl From<DAL> for StateHandle {
    fn from(dal: DAL) -> Self {
        Self(Arc::new(DalStateStore(dal)))
    }
}

impl From<Arc<MemoryStateStore>> for StateHandle {
    fn from(store: Arc<MemoryStateStore>) -> Self {
        Self(store)
    }
}

/// The database as the store: the tables of the schema of the DAL.
pub(crate) struct DalStateStore(DAL);

#[async_trait]
impl StateStore for DalStateStore {
    async fn save_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
    ) -> Result<(), String> {
        self.0
            .checkpoint()
            .save_checkpoint(graph, accumulator, data)
            .await
            .map_err(|e| e.to_string())
    }

    async fn load_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        self.0
            .checkpoint()
            .load_checkpoint(graph, accumulator)
            .await
            .map_err(|e| e.to_string())
    }

    async fn save_boundary(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        sequence_number: i64,
    ) -> Result<(), String> {
        self.0
            .checkpoint()
            .save_boundary(graph, accumulator, data, sequence_number)
            .await
            .map_err(|e| e.to_string())
    }

    async fn save_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        capacity: i32,
    ) -> Result<(), String> {
        self.0
            .checkpoint()
            .save_state_buffer(graph, accumulator, data, capacity)
            .await
            .map_err(|e| e.to_string())
    }

    async fn load_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<(Vec<u8>, i32)>, String> {
        self.0
            .checkpoint()
            .load_state_buffer(graph, accumulator)
            .await
            .map_err(|e| e.to_string())
    }

    async fn save_reactor_state(
        &self,
        graph: &str,
        cache: Vec<u8>,
        dirty: Vec<u8>,
        sequential_queue: Option<Vec<u8>>,
    ) -> Result<(), String> {
        self.0
            .checkpoint()
            .save_reactor_state(graph, cache, dirty, sequential_queue)
            .await
            .map_err(|e| e.to_string())
    }

    async fn load_reactor_state(&self, graph: &str) -> Result<Option<ReactorStateRow>, String> {
        self.0
            .checkpoint()
            .load_reactor_state(graph)
            .await
            .map_err(|e| e.to_string())
    }

    async fn insert_firing(
        &self,
        reactor: &str,
        tenant: &str,
        payload: Option<Vec<u8>>,
    ) -> Result<(), String> {
        let fired_at = crate::database::universal_types::UniversalTimestamp::now();
        self.0
            .reactor_subscriptions()
            .insert_firing(reactor, tenant, payload, fired_at)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// One write of the state of a reactor: a row of the store.
enum Row {
    Checkpoint(String, Vec<u8>),
    Boundary(String, Vec<u8>, i64),
    StateBuffer(String, Vec<u8>, i32),
    Reactor(Vec<u8>, Vec<u8>, Option<Vec<u8>>),
}

/// Which row of a reactor a [`Row`] is: its kind, and its accumulator
/// (empty for the row of the reactor itself).
type RowKey = (u8, String);

impl Row {
    fn key(&self) -> RowKey {
        match self {
            Self::Checkpoint(accumulator, _) => (0, accumulator.clone()),
            Self::Boundary(accumulator, _, _) => (1, accumulator.clone()),
            Self::StateBuffer(accumulator, _, _) => (2, accumulator.clone()),
            Self::Reactor(..) => (3, String::new()),
        }
    }

    /// The bytes that count against the checkpoint sizes: the queue of a
    /// `sequential` reactor does not.
    fn bytes(&self) -> usize {
        match self {
            Self::Checkpoint(_, data) | Self::Boundary(_, data, _) => data.len(),
            Self::StateBuffer(_, data, _) => data.len(),
            Self::Reactor(cache, dirty, _) => cache.len() + dirty.len(),
        }
    }
}

/// The rows of one reactor in a database: the size of each, the check of
/// their sum, and the rows that the check refused.
struct ReactorRows {
    watch: crate::reactor::limits::CheckpointWatch,
    sizes: HashMap<RowKey, usize>,
    /// The newest refused write of each row. The store writes it when the
    /// state fits.
    pending: HashMap<RowKey, Row>,
}

impl ReactorRows {
    fn total(&self) -> usize {
        self.sizes.values().sum()
    }

    /// The largest accumulators, by the bytes of their rows.
    fn largest(sizes: &HashMap<RowKey, usize>, limit: usize) -> Vec<(String, usize)> {
        let mut by_name: HashMap<&str, usize> = HashMap::new();
        for ((kind, accumulator), bytes) in sizes {
            if *kind != 3 {
                *by_name.entry(accumulator.as_str()).or_default() += bytes;
            }
        }
        let mut sizes: Vec<(String, usize)> = by_name
            .into_iter()
            .map(|(name, bytes)| (name.to_string(), bytes))
            .collect();
        sizes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        sizes.truncate(limit);
        sizes
    }
}

/// The checkpoint sizes of the reactors of one scheduler that keeps its
/// state in a database (CLOACINA-T-1380). One book for the scheduler: the
/// stores of a reactor and of its accumulators share it.
pub(crate) struct LimitBook {
    limits: crate::reactor::limits::ReactorLimits,
    /// By tenant and reactor name.
    reactors: Mutex<HashMap<(Option<String>, String), ReactorRows>>,
}

impl LimitBook {
    pub(crate) fn new(limits: crate::reactor::limits::ReactorLimits) -> Arc<Self> {
        Arc::new(Self {
            limits,
            reactors: Mutex::new(HashMap::new()),
        })
    }

    /// The state of the reactor, when its last write was over the maximum.
    /// The store did not write it.
    pub(crate) fn over_max(
        &self,
        tenant: Option<&str>,
        reactor: &str,
    ) -> Option<crate::reactor::limits::CheckpointOverMax> {
        self.reactors
            .lock()
            .expect("limit book lock")
            .get(&(tenant.map(str::to_string), reactor.to_string()))
            .and_then(|rows| rows.watch.over_max().cloned())
    }
}

/// A database store with the checkpoint sizes of
/// [`ReactorLimits`](crate::reactor::limits::ReactorLimits) (CLOACINA-T-1380).
///
/// In a database, the state of a reactor is the same rows as the checkpoint
/// of a graph runner. They are the row of the reactor, and the checkpoint, the
/// boundary and the state buffer of each accumulator. This store counts the
/// bytes of those rows, without the queue of a `sequential` reactor. Before
/// each write, it asks the same
/// [`CheckpointWatch`](crate::reactor::limits::CheckpointWatch) as a runner:
///
/// - Over the warning size: the store counts it, logs it, and writes it.
/// - Over the maximum: the store counts it and logs it, but does not write
///   it. The write gives an error that names the setting. The reactor
///   continues to run. When the state fits again, the store writes the
///   refused rows, before the write that fits.
///
/// While the state is over the maximum, the store does not tell a stream
/// source that its events are safe.
pub(crate) struct LimitedStateStore {
    inner: StateHandle,
    book: Arc<LimitBook>,
    tenant: Option<String>,
}

impl LimitedStateStore {
    pub(crate) fn new(inner: StateHandle, book: Arc<LimitBook>, tenant: Option<&str>) -> Self {
        Self {
            inner,
            book,
            tenant: tenant.map(str::to_string),
        }
    }

    fn key(&self, graph: &str) -> (Option<String>, String) {
        (self.tenant.clone(), graph.to_string())
    }

    async fn store(&self, graph: &str, row: Row) -> Result<(), String> {
        match row {
            Row::Checkpoint(accumulator, data) => {
                self.inner.save_checkpoint(graph, &accumulator, data).await
            }
            Row::Boundary(accumulator, data, sequence_number) => {
                self.inner
                    .save_boundary(graph, &accumulator, data, sequence_number)
                    .await
            }
            Row::StateBuffer(accumulator, data, capacity) => {
                self.inner
                    .save_state_buffer(graph, &accumulator, data, capacity)
                    .await
            }
            Row::Reactor(cache, dirty, queue) => {
                self.inner
                    .save_reactor_state(graph, cache, dirty, queue)
                    .await
            }
        }
    }

    /// Checks the state of the reactor with `row` in it. Then writes the rows
    /// that the check refused before, and `row`.
    async fn write(&self, graph: &str, row: Row) -> Result<(), String> {
        let mut rows: Vec<Row> = {
            let mut reactors = self.book.reactors.lock().expect("limit book lock");
            let book = reactors
                .entry(self.key(graph))
                .or_insert_with(|| ReactorRows {
                    watch: crate::reactor::limits::CheckpointWatch::new(self.book.limits, graph),
                    sizes: HashMap::new(),
                    pending: HashMap::new(),
                });
            let key = row.key();
            book.sizes.insert(key.clone(), row.bytes());
            let total = book.total();
            let sizes = &book.sizes;
            let stored = book.watch.check(total, || {
                ReactorRows::largest(sizes, crate::reactor::limits::LARGEST_ACCUMULATORS_SHOWN)
            });
            if !stored {
                book.pending.insert(key, row);
                return Err(book.watch.refusal().unwrap_or_default());
            }
            book.pending.remove(&key);
            let mut rows: Vec<Row> = book.pending.drain().map(|(_, row)| row).collect();
            rows.push(row);
            rows
        };
        while !rows.is_empty() {
            let row = rows.remove(0);
            let key = row.key();
            // A failed write of the database: the rows not yet written wait
            // for the next write, unless a newer one of the same row waits.
            let again = match &row {
                Row::Checkpoint(a, d) => Row::Checkpoint(a.clone(), d.clone()),
                Row::Boundary(a, d, s) => Row::Boundary(a.clone(), d.clone(), *s),
                Row::StateBuffer(a, d, c) => Row::StateBuffer(a.clone(), d.clone(), *c),
                Row::Reactor(c, d, q) => Row::Reactor(c.clone(), d.clone(), q.clone()),
            };
            if let Err(e) = self.store(graph, row).await {
                // The last row is the caller's own: its error is the answer,
                // and the caller writes it again.
                if !rows.is_empty() {
                    let mut reactors = self.book.reactors.lock().expect("limit book lock");
                    if let Some(book) = reactors.get_mut(&self.key(graph)) {
                        book.pending.entry(key).or_insert(again);
                        let last = rows.len() - 1;
                        for row in rows.drain(..last) {
                            book.pending.entry(row.key()).or_insert(row);
                        }
                    }
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// Counts a row that the store read at a start: it is in the database.
    fn loaded(&self, graph: &str, key: RowKey, bytes: usize) {
        let mut reactors = self.book.reactors.lock().expect("limit book lock");
        let book = reactors
            .entry(self.key(graph))
            .or_insert_with(|| ReactorRows {
                watch: crate::reactor::limits::CheckpointWatch::new(self.book.limits, graph),
                sizes: HashMap::new(),
                pending: HashMap::new(),
            });
        book.pending.remove(&key);
        book.sizes.insert(key, bytes);
    }
}

#[async_trait]
impl StateStore for LimitedStateStore {
    async fn save_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
    ) -> Result<(), String> {
        self.write(graph, Row::Checkpoint(accumulator.to_string(), data))
            .await
    }

    async fn load_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        let row = self.inner.load_checkpoint(graph, accumulator).await?;
        if let Some(data) = &row {
            self.loaded(graph, (0, accumulator.to_string()), data.len());
        }
        Ok(row)
    }

    async fn save_boundary(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        sequence_number: i64,
    ) -> Result<(), String> {
        self.write(
            graph,
            Row::Boundary(accumulator.to_string(), data, sequence_number),
        )
        .await
    }

    async fn save_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        capacity: i32,
    ) -> Result<(), String> {
        self.write(
            graph,
            Row::StateBuffer(accumulator.to_string(), data, capacity),
        )
        .await
    }

    async fn load_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<(Vec<u8>, i32)>, String> {
        let row = self.inner.load_state_buffer(graph, accumulator).await?;
        if let Some((data, _)) = &row {
            self.loaded(graph, (2, accumulator.to_string()), data.len());
        }
        Ok(row)
    }

    async fn save_reactor_state(
        &self,
        graph: &str,
        cache: Vec<u8>,
        dirty: Vec<u8>,
        sequential_queue: Option<Vec<u8>>,
    ) -> Result<(), String> {
        self.write(graph, Row::Reactor(cache, dirty, sequential_queue))
            .await
    }

    async fn load_reactor_state(&self, graph: &str) -> Result<Option<ReactorStateRow>, String> {
        let row = self.inner.load_reactor_state(graph).await?;
        if let Some((cache, dirty, _)) = &row {
            self.loaded(graph, (3, String::new()), cache.len() + dirty.len());
        }
        Ok(row)
    }

    fn event_consumed(&self, graph: &str, accumulator: &str) {
        self.inner.event_consumed(graph, accumulator);
    }

    fn source_event_consumed(
        &self,
        graph: &str,
        accumulator: &str,
        taken: u64,
        ack: &Arc<dyn crate::accumulator::SourceAck>,
    ) {
        // Over the maximum nothing of the reactor is stored: the source is
        // told with a later event, when the state fits again.
        if self.book.over_max(self.tenant.as_deref(), graph).is_some() {
            return;
        }
        self.inner
            .source_event_consumed(graph, accumulator, taken, ack);
    }

    fn reactor_state_format(&self) -> ReactorStateFormat {
        self.inner.reactor_state_format()
    }

    fn stores_at_a_checkpoint(&self) -> bool {
        self.inner.stores_at_a_checkpoint()
    }

    fn fire_after_restore(&self) -> bool {
        self.inner.fire_after_restore()
    }

    async fn insert_firing(
        &self,
        reactor: &str,
        tenant: &str,
        payload: Option<Vec<u8>>,
    ) -> Result<(), String> {
        self.inner.insert_firing(reactor, tenant, payload).await
    }
}

/// The rows of one accumulator in a [`StateSnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AccumulatorState {
    /// The checkpoint bytes of the accumulator.
    pub checkpoint: Option<Vec<u8>>,
    /// The last boundary bytes and their sequence number.
    pub boundary: Option<(Vec<u8>, i64)>,
    /// The state buffer bytes and their capacity.
    pub state_buffer: Option<(Vec<u8>, i32)>,
}

impl AccumulatorState {
    /// The bytes of the rows of the accumulator.
    pub fn bytes(&self) -> usize {
        self.checkpoint.as_ref().map_or(0, Vec::len)
            + self.boundary.as_ref().map_or(0, |(data, _)| data.len())
            + self.state_buffer.as_ref().map_or(0, |(data, _)| data.len())
    }
}

/// One firing a [`MemoryStateStore`] holds until its runner sends it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FiringRecord {
    /// The name of the reactor that fired.
    pub reactor: String,
    /// The tenant of the reactor.
    pub tenant: String,
    /// The bytes of the firing, if any.
    pub payload: Option<Vec<u8>>,
    /// When the reactor fired (Unix milliseconds).
    pub fired_at_unix_ms: i64,
}

/// All the state of a [`MemoryStateStore`] at one moment: the reactors and
/// their accumulators together. This is the body of the checkpoint of a
/// runner.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot {
    /// By reactor name.
    pub reactors: HashMap<String, ReactorStateRow>,
    /// By reactor name, then accumulator name.
    pub accumulators: HashMap<String, HashMap<String, AccumulatorState>>,
}

impl StateSnapshot {
    /// Encodes the snapshot as bincode bytes.
    ///
    /// # Errors
    /// Returns an error text when bincode cannot serialize the snapshot.
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        bincode::serialize(self).map_err(|e| format!("checkpoint serialization failed: {e}"))
    }

    /// Decodes a snapshot from bincode bytes.
    ///
    /// # Errors
    /// Returns an error text when `bytes` is not a readable snapshot.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        bincode::deserialize(bytes).map_err(|e| format!("checkpoint is not readable: {e}"))
    }

    /// The bytes of the queues of the `sequential` reactors
    /// (CLOACINA-T-1327). The limits on a checkpoint count its size without
    /// them; the queue has its own cap.
    pub fn queue_bytes(&self) -> usize {
        self.reactors
            .values()
            .filter_map(|(_, _, queue)| queue.as_ref())
            .map(Vec::len)
            .sum()
    }

    /// The `limit` largest accumulators, with the bytes of the rows of each,
    /// the largest first. Accumulators of the same size are in name order.
    pub fn largest_accumulators(&self, limit: usize) -> Vec<(String, usize)> {
        let mut sizes: Vec<(String, usize)> = self
            .accumulators
            .values()
            .flatten()
            .map(|(name, state)| (name.clone(), state.bytes()))
            .collect();
        sizes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        sizes.truncate(limit);
        sizes
    }
}

#[derive(Default)]
struct MemoryState {
    snapshot: StateSnapshot,
    firings: Vec<FiringRecord>,
    /// By accumulator name: the socket events it has taken all the way.
    consumed: HashMap<String, u64>,
    /// By accumulator name: its stream source, and how many of the source's
    /// events it has taken all the way.
    sources: HashMap<String, SourceTaken>,
}

/// A stream source, and how many of its events the accumulator took all the
/// way (CLOACINA-T-1323). The count belongs to this source. A source that
/// starts again counts from zero and has another `ack`.
#[derive(Clone)]
pub struct SourceTaken {
    /// The handle that tells the source what the host stored.
    pub ack: Arc<dyn crate::accumulator::SourceAck>,
    /// How many events of the source the accumulator took all the way.
    pub taken: u64,
}

impl SourceTaken {
    /// Tells the source that the host stored the events up to this count.
    pub fn durable(&self) {
        self.ack.durable(self.taken);
    }
}

/// The store of a graph runner: the state is in memory, and the runner sends
/// [`MemoryStateStore::snapshot`] to the server as its checkpoint.
#[derive(Default)]
pub struct MemoryStateStore {
    state: Mutex<MemoryState>,
    /// Raised by one on each write.
    version: AtomicU64,
    changed: tokio::sync::Notify,
}

impl MemoryStateStore {
    /// Makes an empty store.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// A store that starts from a checkpoint.
    pub fn restored(snapshot: StateSnapshot) -> Arc<Self> {
        let store = Self::default();
        store.state.lock().expect("state lock").snapshot = snapshot;
        Arc::new(store)
    }

    /// The state now, and its version. Two calls give the same version when
    /// no write came between them.
    pub fn snapshot(&self) -> (u64, StateSnapshot) {
        let state = self.state.lock().expect("state lock");
        (self.version.load(Ordering::SeqCst), state.snapshot.clone())
    }

    /// The version of the state now. It goes up by one on each write.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// The firings recorded since the last call.
    pub fn take_firings(&self) -> Vec<FiringRecord> {
        std::mem::take(&mut self.state.lock().expect("state lock").firings)
    }

    /// By accumulator name: how many events from its socket channel it has
    /// taken all the way (CLOACINA-T-1320).
    pub fn consumed(&self) -> HashMap<String, u64> {
        self.state.lock().expect("state lock").consumed.clone()
    }

    /// What each stream source has had taken all the way (CLOACINA-T-1323).
    /// A runner reads it before a checkpoint, and calls
    /// [`SourceTaken::durable`] on each when the server has stored it.
    pub fn sources(&self) -> Vec<SourceTaken> {
        self.state
            .lock()
            .expect("state lock")
            .sources
            .values()
            .cloned()
            .collect()
    }

    /// Waits for the next write.
    pub async fn changed(&self) {
        self.changed.notified().await
    }

    /// Applies a write. `apply` says whether it changed the state. A write of
    /// what is there already raises no version and wakes no waiter. So a
    /// runner does not take a checkpoint for it.
    fn write(&self, apply: impl FnOnce(&mut MemoryState) -> bool) {
        {
            let mut state = self.state.lock().expect("state lock");
            if !apply(&mut state) {
                return;
            }
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        self.changed.notify_one();
    }

    fn accumulator<T>(
        &self,
        graph: &str,
        accumulator: &str,
        read: impl FnOnce(&AccumulatorState) -> Option<T>,
    ) -> Option<T> {
        let state = self.state.lock().expect("state lock");
        state
            .snapshot
            .accumulators
            .get(graph)
            .and_then(|by_name| by_name.get(accumulator))
            .and_then(read)
    }
}

/// Puts `new` in `slot`, and tells whether that changed it.
fn replace<T: PartialEq>(slot: &mut T, new: T) -> bool {
    if *slot == new {
        return false;
    }
    *slot = new;
    true
}

fn accumulator_mut<'a>(
    state: &'a mut MemoryState,
    graph: &str,
    accumulator: &str,
) -> &'a mut AccumulatorState {
    state
        .snapshot
        .accumulators
        .entry(graph.to_string())
        .or_default()
        .entry(accumulator.to_string())
        .or_default()
}

#[async_trait]
impl StateStore for MemoryStateStore {
    fn reactor_state_format(&self) -> ReactorStateFormat {
        ReactorStateFormat::Bytes
    }

    fn fire_after_restore(&self) -> bool {
        true
    }

    fn stores_at_a_checkpoint(&self) -> bool {
        true
    }

    fn source_event_consumed(
        &self,
        _graph: &str,
        accumulator: &str,
        taken: u64,
        ack: &Arc<dyn crate::accumulator::SourceAck>,
    ) {
        self.state.lock().expect("state lock").sources.insert(
            accumulator.to_string(),
            SourceTaken {
                ack: ack.clone(),
                taken,
            },
        );
        self.changed.notify_one();
    }

    fn event_consumed(&self, _graph: &str, accumulator: &str) {
        *self
            .state
            .lock()
            .expect("state lock")
            .consumed
            .entry(accumulator.to_string())
            .or_default() += 1;
        self.changed.notify_one();
    }

    async fn save_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
    ) -> Result<(), String> {
        self.write(|s| {
            replace(
                &mut accumulator_mut(s, graph, accumulator).checkpoint,
                Some(data),
            )
        });
        Ok(())
    }

    async fn load_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        Ok(self.accumulator(graph, accumulator, |a| a.checkpoint.clone()))
    }

    async fn save_boundary(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        sequence_number: i64,
    ) -> Result<(), String> {
        self.write(|s| {
            replace(
                &mut accumulator_mut(s, graph, accumulator).boundary,
                Some((data, sequence_number)),
            )
        });
        Ok(())
    }

    async fn save_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        capacity: i32,
    ) -> Result<(), String> {
        self.write(|s| {
            replace(
                &mut accumulator_mut(s, graph, accumulator).state_buffer,
                Some((data, capacity)),
            )
        });
        Ok(())
    }

    async fn load_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<(Vec<u8>, i32)>, String> {
        Ok(self.accumulator(graph, accumulator, |a| a.state_buffer.clone()))
    }

    async fn save_reactor_state(
        &self,
        graph: &str,
        cache: Vec<u8>,
        dirty: Vec<u8>,
        sequential_queue: Option<Vec<u8>>,
    ) -> Result<(), String> {
        self.write(|s| {
            let new = (cache, dirty, sequential_queue);
            if s.snapshot.reactors.get(graph) == Some(&new) {
                return false;
            }
            s.snapshot.reactors.insert(graph.to_string(), new);
            true
        });
        Ok(())
    }

    async fn load_reactor_state(&self, graph: &str) -> Result<Option<ReactorStateRow>, String> {
        Ok(self
            .state
            .lock()
            .expect("state lock")
            .snapshot
            .reactors
            .get(graph)
            .cloned())
    }

    async fn insert_firing(
        &self,
        reactor: &str,
        tenant: &str,
        payload: Option<Vec<u8>>,
    ) -> Result<(), String> {
        let record = FiringRecord {
            reactor: reactor.to_string(),
            tenant: tenant.to_string(),
            payload,
            fired_at_unix_ms: chrono::Utc::now().timestamp_millis(),
        };
        self.write(|s| {
            s.firings.push(record);
            true
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_restored_store_reads_what_the_first_store_wrote() {
        let first = MemoryStateStore::new();
        first.save_checkpoint("rx", "a", vec![1]).await.unwrap();
        first.save_boundary("rx", "a", vec![2], 7).await.unwrap();
        first
            .save_state_buffer("rx", "b", vec![3], 4)
            .await
            .unwrap();
        first
            .save_reactor_state("rx", vec![4], vec![5], Some(vec![6]))
            .await
            .unwrap();
        let (version, snapshot) = first.snapshot();
        assert_eq!(version, 4);

        let bytes = snapshot.to_bytes().unwrap();
        let second = MemoryStateStore::restored(StateSnapshot::from_bytes(&bytes).unwrap());
        assert_eq!(
            second.load_checkpoint("rx", "a").await.unwrap(),
            Some(vec![1])
        );
        assert_eq!(
            second.load_state_buffer("rx", "b").await.unwrap(),
            Some((vec![3], 4))
        );
        assert_eq!(
            second.load_reactor_state("rx").await.unwrap(),
            Some((vec![4], vec![5], Some(vec![6])))
        );
        assert_eq!(second.load_checkpoint("rx", "none").await.unwrap(), None);
        assert_eq!(second.load_reactor_state("other").await.unwrap(), None);
        assert_eq!(second.snapshot().1, snapshot);
    }

    /// CLOACINA-T-1327: what the limits on a checkpoint measure.
    #[tokio::test]
    async fn a_snapshot_gives_its_queue_bytes_and_its_largest_accumulators() {
        let store = MemoryStateStore::new();
        store
            .save_checkpoint("rx", "small", vec![0; 3])
            .await
            .unwrap();
        store
            .save_boundary("rx", "big", vec![0; 40], 1)
            .await
            .unwrap();
        store
            .save_checkpoint("rx", "big", vec![0; 10])
            .await
            .unwrap();
        store
            .save_state_buffer("rx", "middle", vec![0; 20], 4)
            .await
            .unwrap();
        store
            .save_reactor_state("rx", vec![1], vec![2], Some(vec![0; 100]))
            .await
            .unwrap();
        let snapshot = store.snapshot().1;
        assert_eq!(snapshot.queue_bytes(), 100);
        assert_eq!(
            snapshot.largest_accumulators(2),
            [("big".to_string(), 50), ("middle".to_string(), 20)]
        );
        assert_eq!(StateSnapshot::default().queue_bytes(), 0);
    }

    /// CLOACINA-T-1327: the store of a runner keeps a value as its bytes. The
    /// JSON of the database rows is a list of numbers.
    #[test]
    fn a_runners_store_keeps_values_as_bytes() {
        let store = MemoryStateStore::new();
        assert_eq!(store.reactor_state_format(), ReactorStateFormat::Bytes);
        let cache: HashMap<String, Vec<u8>> = HashMap::from([("a".to_string(), vec![200; 1000])]);
        let bytes = ReactorStateFormat::Bytes.encode(&cache).unwrap();
        assert!(bytes.len() < 1040, "{} bytes", bytes.len());
        assert!(bytes.windows(1000).any(|w| w == &[200u8; 1000][..]));
        let back: HashMap<String, Vec<u8>> = ReactorStateFormat::Bytes.decode(&bytes).unwrap();
        assert_eq!(back, cache);

        let json = ReactorStateFormat::Json.encode(&cache).unwrap();
        assert!(json.len() > 3 * 1000, "{} bytes", json.len());
        let back: HashMap<String, Vec<u8>> = ReactorStateFormat::Json.decode(&json).unwrap();
        assert_eq!(back, cache);
    }

    #[tokio::test]
    async fn firings_are_taken_once_and_are_not_in_the_snapshot() {
        let store = MemoryStateStore::new();
        store
            .insert_firing("rx", "public", Some(vec![9]))
            .await
            .unwrap();
        assert_eq!(store.snapshot().1, StateSnapshot::default());
        let firings = store.take_firings();
        assert_eq!(firings.len(), 1);
        assert_eq!(firings[0].reactor, "rx");
        assert_eq!(firings[0].payload, Some(vec![9]));
        assert!(store.take_firings().is_empty());
    }

    #[tokio::test]
    async fn a_write_of_what_is_there_raises_no_version() {
        let store = MemoryStateStore::new();
        store
            .save_reactor_state("rx", vec![1], vec![2], None)
            .await
            .unwrap();
        store.save_boundary("rx", "a", vec![3], 1).await.unwrap();
        let version = store.version();
        store
            .save_reactor_state("rx", vec![1], vec![2], None)
            .await
            .unwrap();
        store.save_boundary("rx", "a", vec![3], 1).await.unwrap();
        assert_eq!(store.version(), version);
        store.save_boundary("rx", "a", vec![3], 2).await.unwrap();
        assert_eq!(store.version(), version + 1);
    }

    #[tokio::test]
    async fn a_write_wakes_a_waiter() {
        let store = MemoryStateStore::new();
        let waiter = {
            let store = store.clone();
            tokio::spawn(async move { store.changed().await })
        };
        tokio::task::yield_now().await;
        store.save_checkpoint("rx", "a", vec![1]).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
            .await
            .expect("the waiter is woken")
            .unwrap();
    }
}
