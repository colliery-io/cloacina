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
//! the store is the database ([`DalStateStore`]). In a graph runner on an
//! agent there is no database: the store is [`MemoryStateStore`], and the
//! runner sends the whole of it to the server as one checkpoint
//! ([`StateSnapshot`]), so the reactor and its accumulators are always
//! stored together.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::dal::unified::DAL;

/// The reactor state of one reactor: cache, dirty flags, sequential queue.
pub type ReactorStateRow = (Vec<u8>, Vec<u8>, Option<Vec<u8>>);

/// The state of a reactor and its accumulators, by the name of the reactor
/// (`graph`) and of the accumulator.
#[async_trait]
pub trait StateStore: Send + Sync + 'static {
    async fn save_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
    ) -> Result<(), String>;

    async fn load_checkpoint(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<Vec<u8>>, String>;

    async fn save_boundary(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        sequence_number: i64,
    ) -> Result<(), String>;

    async fn save_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
        data: Vec<u8>,
        capacity: i32,
    ) -> Result<(), String>;

    async fn load_state_buffer(
        &self,
        graph: &str,
        accumulator: &str,
    ) -> Result<Option<(Vec<u8>, i32)>, String>;

    async fn save_reactor_state(
        &self,
        graph: &str,
        cache: Vec<u8>,
        dirty: Vec<u8>,
        sequential_queue: Option<Vec<u8>>,
    ) -> Result<(), String>;

    async fn load_reactor_state(&self, graph: &str) -> Result<Option<ReactorStateRow>, String>;

    /// An accumulator has taken one event from its socket channel all the
    /// way: processed, its boundary (if any) sent to the reactor, and its
    /// own state saved (CLOACINA-T-1320). A graph runner counts these to
    /// know which injected events a checkpoint covers. A database store
    /// does nothing.
    fn event_consumed(&self, graph: &str, accumulator: &str) {
        let _ = (graph, accumulator);
    }

    /// An accumulator has taken `taken` events of its stream source all the
    /// way (CLOACINA-T-1323); `ack` tells the source what is stored. A
    /// database store has saved the event's boundary by now, so it tells the
    /// source at once. A graph runner's store keeps the count until the
    /// server has stored a checkpoint that covers it.
    fn source_event_consumed(
        &self,
        graph: &str,
        accumulator: &str,
        taken: u64,
        ack: &Arc<dyn super::accumulator::SourceAck>,
    ) {
        let _ = (graph, accumulator);
        ack.durable(taken);
    }

    /// Whether a `latest` reactor that starts from state in this store fires
    /// once with the restored values (CLOACINA-T-1320). A graph runner's
    /// store says yes: a reactor starts again there after a crash or a move
    /// to another agent, and a firing that was running then runs again. A
    /// database store says no: a daemon that starts fires nothing by itself.
    fn fire_after_restore(&self) -> bool {
        false
    }

    /// Record one firing of `reactor` for the tenant's subscribed workflows.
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

/// The database as the store: the tables of the DAL's schema.
pub struct DalStateStore(DAL);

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

/// One accumulator's rows in a [`StateSnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AccumulatorState {
    pub checkpoint: Option<Vec<u8>>,
    pub boundary: Option<(Vec<u8>, i64)>,
    pub state_buffer: Option<(Vec<u8>, i32)>,
}

/// One firing a [`MemoryStateStore`] holds until its runner sends it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FiringRecord {
    pub reactor: String,
    pub tenant: String,
    pub payload: Option<Vec<u8>>,
    /// When the reactor fired (Unix milliseconds).
    pub fired_at_unix_ms: i64,
}

/// All the state of a [`MemoryStateStore`] at one moment: the reactors and
/// their accumulators together. This is the body of a runner's checkpoint.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot {
    /// By reactor name.
    pub reactors: HashMap<String, ReactorStateRow>,
    /// By reactor name, then accumulator name.
    pub accumulators: HashMap<String, HashMap<String, AccumulatorState>>,
}

impl StateSnapshot {
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        bincode::serialize(self).map_err(|e| format!("checkpoint serialization failed: {e}"))
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        bincode::deserialize(bytes).map_err(|e| format!("checkpoint is not readable: {e}"))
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

/// A stream source and how many of its events were taken all the way
/// (CLOACINA-T-1323). The count belongs to this source: a source that starts
/// again counts from zero and has another `ack`.
#[derive(Clone)]
pub struct SourceTaken {
    pub ack: Arc<dyn super::accumulator::SourceAck>,
    pub taken: u64,
}

impl SourceTaken {
    /// Tell the source that the events up to this count are stored.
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
    /// nothing was written between them.
    pub fn snapshot(&self) -> (u64, StateSnapshot) {
        let state = self.state.lock().expect("state lock");
        (self.version.load(Ordering::SeqCst), state.snapshot.clone())
    }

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

    /// Wait for the next write.
    pub async fn changed(&self) {
        self.changed.notified().await
    }

    /// Apply a write. `apply` says whether it changed the state: a write
    /// of what is there already raises no version and wakes no waiter, so a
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

/// Put `new` in `slot`; whether that changed it.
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
    fn fire_after_restore(&self) -> bool {
        true
    }

    fn source_event_consumed(
        &self,
        _graph: &str,
        accumulator: &str,
        taken: u64,
        ack: &Arc<dyn super::accumulator::SourceAck>,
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
