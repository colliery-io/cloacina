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

//! The unit tests of `runtime`.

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

    let reactor = ReactorRuntime::new(
        graph,
        ReactionMode::WhenAny,
        InputStrategy::Latest,
        acc_rx,
        manual_rx,
        shutdown_rx,
    );

    let handle = tokio::spawn(reactor.run());

    // Push a boundary
    let bytes = crate::computation_graph::types::serialize(&42u32).unwrap();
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

    let reactor = ReactorRuntime::new(
        graph,
        ReactionMode::WhenAny,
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

    let reactor = ReactorRuntime::new(
        graph,
        ReactionMode::WhenAny,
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
            crate::computation_graph::types::serialize(&1u32).unwrap(),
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
) -> (ReactorRuntime, SeenRuns) {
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
    let reactor = ReactorRuntime::new(
        graph,
        ReactionMode::WhenAll,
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
        crate::computation_graph::types::serialize(&value).unwrap(),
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
    let reactor = ReactorRuntime::new(
        graph,
        ReactionMode::WhenAny,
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
    let reactor = ReactorRuntime::new(
        graph,
        ReactionMode::WhenAny,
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
    let reactor = ReactorRuntime::new(
        graph,
        ReactionMode::WhenAny,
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
    use crate::reactor::state_store::{MemoryStateStore, StateStore};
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
        let reactor = ReactorRuntime::new(
            graph,
            ReactionMode::WhenAny,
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

// CLOACINA-T-1441: the tests below fix the behaviour of `ReactorRuntime::run`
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
    criteria: ReactionMode,
    strategy: InputStrategy,
) -> (ReactorRuntime, Rig) {
    let (acc_tx, acc_rx) = mpsc::channel(10);
    let (manual_tx, manual_rx) = mpsc::channel(10);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let reactor = ReactorRuntime::new(graph, criteria, strategy, acc_rx, manual_rx, shutdown_rx);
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
pub(crate) struct RecordingStore {
    fail: AtomicBool,
    saves: std::sync::Mutex<Vec<crate::reactor::state_store::ReactorStateRow>>,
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
impl crate::reactor::state_store::StateStore for RecordingStore {
    async fn save_checkpoint(&self, _: &str, _: &str, _: Vec<u8>) -> Result<(), String> {
        Ok(())
    }
    async fn load_checkpoint(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }
    async fn save_boundary(&self, _: &str, _: &str, _: Vec<u8>, _: i64) -> Result<(), String> {
        Ok(())
    }
    async fn save_state_buffer(&self, _: &str, _: &str, _: Vec<u8>, _: i32) -> Result<(), String> {
        Ok(())
    }
    async fn load_state_buffer(&self, _: &str, _: &str) -> Result<Option<(Vec<u8>, i32)>, String> {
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
    ) -> Result<Option<crate::reactor::state_store::ReactorStateRow>, String> {
        Ok(self.saves.lock().unwrap().last().cloned())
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

fn store_handle(store: &Arc<RecordingStore>) -> crate::reactor::state_store::StateHandle {
    crate::reactor::state_store::StateHandle::new(store.clone())
}

/// A paused `latest` reactor fires on no boundary and on no manual
/// command. After resume, the next boundary fires.
#[tokio::test]
async fn a_paused_latest_reactor_fires_only_after_resume() {
    let (graph, runs) = byte_graph();
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Latest);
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
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Sequential);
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
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAll, InputStrategy::Latest);
    // `when_all(a, b)`: the boundary of `b` alone does not fire.
    let reactor = reactor.with_expected_sources(vec![SourceName::new("a"), SourceName::new("b")]);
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
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Latest);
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
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Sequential);
    let handle = tokio::spawn(reactor.run());
    rig.manual_tx.send(ManualCommand::ForceFire).await.unwrap();
    tokio::time::sleep(WAIT).await;
    assert!(runs.lock().unwrap().is_empty());
    stop(&rig, handle).await;
}

/// A fire writes a firing row under the tenant, and stores the state when it
/// ends. So a restart does not run it again, also when it failed. A failed
/// fire adds one to the failure counter.
#[tokio::test]
async fn a_fire_writes_a_firing_row_and_stores_the_state() {
    let store = Arc::new(RecordingStore::default());
    let (graph, runs) = byte_graph();
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Latest);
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
    assert_eq!(store.save_count(), 1, "a failed fire stores the state");
    assert_eq!(handle_r.stats.failures(), 1);
    assert_eq!(handle_r.stats.fires(), 0);

    rig.acc_tx
        .send((SourceName::new("a"), vec![1]))
        .await
        .unwrap();
    tokio::time::sleep(WAIT).await;
    assert_eq!(store.save_count(), 2, "a successful fire stores the state");
    assert_eq!(handle_r.stats.fires(), 1);
    assert_eq!(
        *store.firings.lock().unwrap(),
        vec![
            ("g".to_string(), "t".to_string()),
            ("g".to_string(), "t".to_string())
        ]
    );
    stop(&rig, handle).await;
    assert_eq!(store.save_count(), 3, "shutdown stores the state");
}

/// Five failed state writes in a row put the reactor in `Degraded`. The
/// next successful write puts it back in `Live`.
#[tokio::test]
async fn failed_state_writes_degrade_the_reactor_until_one_succeeds() {
    let store = Arc::new(RecordingStore::default());
    store.fail.store(true, Ordering::SeqCst);
    let (graph, _runs) = byte_graph();
    let (health_tx, health_rx) = reactor_health_channel();
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Latest);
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
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Sequential);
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

/// CLOACINA-T-1794: one state write answers each barrier that is in the
/// channel.
#[tokio::test]
async fn one_state_write_answers_the_barriers_in_the_channel() {
    let store = Arc::new(RecordingStore::default());
    let (graph, _runs) = byte_graph();
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Sequential);
    let reactor = reactor
        .with_graph_name("g".to_string())
        .with_state_store(store_handle(&store));
    let handle_r = reactor.handle();
    handle_r.pause();
    let mut waiters = Vec::new();
    for value in [1, 2, 3] {
        let (answer, waiter) = tokio::sync::oneshot::channel();
        handle_r.barriers.lock().unwrap().push_back(answer);
        waiters.push(waiter);
        for message in [
            (SourceName::new("a"), vec![value]),
            (SourceName::new(PERSIST_BARRIER_SOURCE), Vec::new()),
        ] {
            rig.acc_tx.send(message).await.unwrap();
        }
    }
    let handle = tokio::spawn(reactor.run());
    for waiter in waiters {
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .expect("each waiter gets an answer")
            .unwrap();
    }
    assert_eq!(store.save_count(), 1);
    assert_eq!(store.last_save().1.expect("the queue is stored").len(), 3);
    stop(&rig, handle).await;
}

/// CLOACINA-T-1792: a barrier whose state write fails gives no answer, so its
/// sender does not take the boundary as stored.
#[tokio::test]
async fn a_persist_barrier_with_a_failed_write_gives_no_answer() {
    let store = Arc::new(RecordingStore::default());
    store.fail.store(true, Ordering::SeqCst);
    let (graph, _runs) = byte_graph();
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Latest);
    let reactor = reactor
        .with_graph_name("g".to_string())
        .with_state_store(store_handle(&store));
    let handle_r = reactor.handle();
    let handle = tokio::spawn(reactor.run());
    let (waiter_tx, waiter_rx) = tokio::sync::oneshot::channel();
    handle_r.barriers.lock().unwrap().push_back(waiter_tx);
    rig.acc_tx
        .send((SourceName::new(PERSIST_BARRIER_SOURCE), Vec::new()))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), waiter_rx)
        .await
        .expect("the waiter closes")
        .unwrap_err();
    stop(&rig, handle).await;
}

/// CLOACINA-T-1792: the last state write at shutdown has the boundaries of the
/// channel. The next start runs them with no new boundary.
#[tokio::test]
async fn the_channel_at_shutdown_is_stored_and_the_next_start_runs_it() {
    let store = Arc::new(RecordingStore::default());
    let (graph, runs) = byte_graph();
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Sequential);
    let reactor = reactor
        .with_graph_name("g".to_string())
        .with_state_store(store_handle(&store));
    reactor.handle().pause();
    for value in [1, 2, 3] {
        rig.acc_tx
            .send((SourceName::new("a"), vec![value]))
            .await
            .unwrap();
    }
    rig.shutdown_tx.send(true).unwrap();
    reactor.run().await;
    let (_, seq) = store.last_save();
    assert_eq!(seq.expect("the queue is stored").len(), 3);
    assert!(runs.lock().unwrap().is_empty());

    let (graph, runs) = byte_graph();
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Sequential);
    let reactor = reactor
        .with_graph_name("g".to_string())
        .with_state_store(store_handle(&store));
    let handle = tokio::spawn(reactor.run());
    tokio::time::sleep(WAIT).await;
    assert_eq!(*runs.lock().unwrap(), vec![1, 2, 3]);
    stop(&rig, handle).await;
}

/// The reactor waits in `Warming` until each accumulator is healthy, then
/// goes `Live`. A disconnected accumulator puts it in `Degraded`; its
/// return puts it back in `Live`.
#[tokio::test]
async fn the_reactor_follows_the_health_of_its_accumulators() {
    use crate::accumulator::AccumulatorHealth;
    let (acc_health_tx, acc_health_rx) = watch::channel(AccumulatorHealth::Starting);
    let (graph, _runs) = byte_graph();
    let (health_tx, mut health_rx) = reactor_health_channel();
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Latest);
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
    use crate::accumulator::AccumulatorHealth;
    let (_acc_health_tx, acc_health_rx) = watch::channel(AccumulatorHealth::Connecting);
    let (graph, runs) = byte_graph();
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Latest);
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
    let (reactor, rig) = rig_reactor(graph, ReactionMode::WhenAny, InputStrategy::Sequential);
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
