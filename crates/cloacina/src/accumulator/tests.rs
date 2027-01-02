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

//! The unit tests of `accumulator`.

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

// --- Checkpoint and socket paths of the polling and state runtimes ---

/// A context fed by its socket, with a checkpoint in a memory store.
fn make_stored_ctx(
    name: &str,
) -> (
    StateCtx,
    std::sync::Arc<crate::reactor::state_store::MemoryStateStore>,
) {
    use crate::reactor::state_store::MemoryStateStore;
    let store = MemoryStateStore::new();
    let (mut ctx, boundary_rx, shutdown_tx) = make_state_ctx(name);
    ctx.checkpoint = Some(CheckpointHandle::new(
        store.clone(),
        "graph".to_string(),
        name.to_string(),
    ));
    ((ctx, boundary_rx, shutdown_tx), store)
}

async fn next_boundary(rx: &mut mpsc::Receiver<(SourceName, Vec<u8>)>) -> Vec<u8> {
    tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("boundary should arrive within 2s")
        .expect("boundary channel open")
        .1
}

/// CLOACINA-T-1548: the polling runtime sends its checkpoint at start. It
/// passes the JSON events of its socket through and drops an event that
/// does not decode. It saves each poll output as its checkpoint.
#[tokio::test]
async fn test_polling_accumulator_restores_passes_socket_events_and_checkpoints_polls() {
    let ((ctx, mut boundary_rx, shutdown_tx), _store) = make_stored_ctx("poll_store");
    let handle_copy = ctx.checkpoint.clone().unwrap();
    handle_copy
        .save(&TestBoundary { result: 7.0 })
        .await
        .unwrap();
    let (socket_tx, socket_rx) = mpsc::channel(10);
    let poller = CountingPoller { count: 0, max: 1 };
    let handle = tokio::spawn(polling_accumulator_runtime(poller, ctx, socket_rx));

    let restored: TestBoundary =
        types::deserialize(&next_boundary(&mut boundary_rx).await).unwrap();
    assert_eq!(restored, TestBoundary { result: 7.0 });

    socket_tx.send(b"not json".to_vec()).await.unwrap();
    socket_tx
        .send(serde_json::to_vec(&TestBoundary { result: 9.0 }).unwrap())
        .await
        .unwrap();
    let mut seen = Vec::new();
    for _ in 0..2 {
        let b: TestBoundary = types::deserialize(&next_boundary(&mut boundary_rx).await).unwrap();
        seen.push(b.result);
    }
    seen.sort_by(f64::total_cmp);
    assert_eq!(seen, vec![1.0, 9.0], "one poll output and one socket event");

    // The runtime saves the checkpoint after it sends the boundary.
    let mut checkpoint: Option<TestBoundary> = None;
    for _ in 0..200 {
        checkpoint = handle_copy.load().await.unwrap();
        if checkpoint == Some(TestBoundary { result: 1.0 }) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(checkpoint, Some(TestBoundary { result: 1.0 }));

    shutdown_tx.send(true).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), handle)
        .await
        .expect("polling runtime should shut down within 2 seconds")
        .unwrap();
}

/// CLOACINA-T-1548: the state runtime restores its buffer and sends it at
/// start. It stores the buffer after each write, and drops an event that
/// does not decode.
#[tokio::test]
async fn test_state_accumulator_restores_its_buffer_and_stores_each_write() {
    use crate::reactor::state_store::StateStore;
    let ((ctx, mut boundary_rx, shutdown_tx), store) = make_stored_ctx("state_store");
    store
        .save_state_buffer(
            "graph",
            "state_store",
            serde_json::to_vec(&serde_json::json!([1, 2])).unwrap(),
            3,
        )
        .await
        .unwrap();
    let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(10);
    let acc = StateAccumulator::<serde_json::Value>::new(3);
    let handle = tokio::spawn(state_accumulator_runtime(acc, ctx, socket_rx));

    let window = |bytes: Vec<u8>| -> Vec<i64> {
        let json_bytes: Vec<u8> = types::deserialize(&bytes).unwrap();
        serde_json::from_slice(&json_bytes).unwrap()
    };
    assert_eq!(window(next_boundary(&mut boundary_rx).await), vec![1, 2]);

    socket_tx.send(b"not json".to_vec()).await.unwrap();
    for v in [3_i64, 4] {
        socket_tx
            .send(serde_json::to_vec(&serde_json::json!(v)).unwrap())
            .await
            .unwrap();
    }
    assert_eq!(window(next_boundary(&mut boundary_rx).await), vec![1, 2, 3]);
    assert_eq!(window(next_boundary(&mut boundary_rx).await), vec![2, 3, 4]);

    let (data, capacity) = store
        .load_state_buffer("graph", "state_store")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(capacity, 3);
    let stored: Vec<i64> = serde_json::from_slice(&data).unwrap();
    assert_eq!(stored, vec![2, 3, 4]);

    shutdown_tx.send(true).unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
}

/// CLOACINA-T-1548: the state runtime drops a stored buffer that decodes as
/// neither JSON nor bincode. It sends nothing at start and starts empty.
#[tokio::test]
async fn test_state_accumulator_starts_empty_on_a_buffer_that_does_not_decode() {
    use crate::reactor::state_store::StateStore;
    let ((ctx, mut boundary_rx, shutdown_tx), store) = make_stored_ctx("state_bad");
    store
        .save_state_buffer("graph", "state_bad", vec![0xff, 0x00, 0x13], 3)
        .await
        .unwrap();
    let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(10);
    let acc = StateAccumulator::<serde_json::Value>::new(3);
    let handle = tokio::spawn(state_accumulator_runtime(acc, ctx, socket_rx));

    socket_tx
        .send(serde_json::to_vec(&serde_json::json!(5)).unwrap())
        .await
        .unwrap();
    let json_bytes: Vec<u8> = types::deserialize(&next_boundary(&mut boundary_rx).await).unwrap();
    let list: Vec<i64> = serde_json::from_slice(&json_bytes).unwrap();
    assert_eq!(list, vec![5]);

    shutdown_tx.send(true).unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
}

// --- The end of a runtime whose reactor takes nothing (CLOACINA-T-1402) ---

const LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Keeps the newest count that the runtime told the source.
#[derive(Default)]
struct ToldAck(AtomicU64);
impl SourceAck for ToldAck {
    fn durable(&self, count: u64) {
        self.0.store(count, Ordering::SeqCst);
    }
}

/// A source with no end. It holds `held` for its life, as a Kafka source
/// holds its place in the consumer group.
struct EndlessSource {
    ack: Arc<ToldAck>,
    held: Arc<()>,
}

#[async_trait::async_trait]
impl EventSource for EndlessSource {
    async fn run(
        self,
        events: mpsc::Sender<Vec<u8>>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), AccumulatorError> {
        let _held = self.held;
        // As the source of a provider: it looks at the signal between items.
        while !*shutdown.borrow() {
            if events.send(vec![1]).await.is_err() {
                // It does not end by itself without the signal.
                let _ = shutdown.changed().await;
                break;
            }
        }
        Ok(())
    }

    fn ack(&self) -> Option<Arc<dyn SourceAck>> {
        Some(self.ack.clone())
    }
}

/// The boundaries of an accumulator, its shutdown signal, its task, the acks
/// that its source got, and a weak pointer that ends with the source.
type Started = (
    mpsc::Receiver<(SourceName, Vec<u8>)>,
    watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
    Arc<ToldAck>,
    std::sync::Weak<()>,
);

/// Starts an [`EndlessSource`] behind an accumulator, with room for `room`
/// boundaries and for 2 events.
fn start_endless(room: usize) -> Started {
    let (boundary_tx, boundary_rx) = mpsc::channel(room);
    let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(1);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();
    let ack = Arc::new(ToldAck::default());
    let held = Arc::new(());
    let holds = Arc::downgrade(&held);
    let ctx = AccumulatorContext {
        output: BoundarySender::new(boundary_tx, SourceName::new("acc")),
        name: "acc".to_string(),
        shutdown: shutdown_rx,
        checkpoint: None,
        health: None,
    };
    let source = EndlessSource {
        ack: ack.clone(),
        held,
    };
    let runtime = tokio::spawn(async move {
        let _socket_tx = socket_tx;
        accumulator_runtime_with_source(
            Repeat { grow: 1 },
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig {
                merge_channel_capacity: 2,
            },
            source,
        )
        .await
    });
    (boundary_rx, shutdown_tx, runtime, ack, holds)
}

/// The shutdown signal ends the runtime and its source while the channels are
/// full. The source keeps nothing: a new consumer can take its place. The
/// event that waited for the reactor does not count as taken.
#[tokio::test]
async fn test_a_source_behind_full_channels_ends_at_shutdown() {
    for keep in [true, false] {
        let (boundaries, shutdown, runtime, ack, holds) = start_endless(3);
        while boundaries.len() < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        shutdown.send(true).unwrap();
        let kept = keep.then_some(boundaries);
        tokio::time::timeout(LIMIT, runtime)
            .await
            .unwrap_or_else(|_| panic!("the runtime ends (receiver kept: {keep})"))
            .unwrap();
        assert!(holds.upgrade().is_none(), "the source is gone");
        assert_eq!(ack.0.load(Ordering::SeqCst), 3);
        drop(kept);
    }
}

/// The source gets no ack for an event whose boundary no reactor took. The runtime
/// ends with its source, also with no shutdown signal.
#[tokio::test]
async fn test_a_failed_boundary_send_gives_no_ack() {
    let (mut boundaries, _shutdown, runtime, ack, holds) = start_endless(1);
    boundaries.recv().await.unwrap();
    // One more in the channel, and one that waits.
    while boundaries.is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    drop(boundaries);
    tokio::time::timeout(LIMIT, runtime)
        .await
        .expect("the runtime ends when the reactor is gone")
        .unwrap();
    assert_eq!(ack.0.load(Ordering::SeqCst), 2, "the channel took 2 events");
    assert!(holds.upgrade().is_none(), "the source is gone");
}

/// A stop of the task of the runtime stops its source too.
#[tokio::test]
async fn test_an_abort_of_the_runtime_stops_its_source() {
    let (boundaries, _shutdown, runtime, _ack, holds) = start_endless(1);
    while boundaries.is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    runtime.abort();
    let _ = runtime.await;
    tokio::time::timeout(LIMIT, async {
        while holds.upgrade().is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the source is gone");
}

/// A context with room for one boundary, and a store. The caller fills it.
fn make_full_ctx() -> (
    StateCtx,
    std::sync::Arc<crate::reactor::state_store::MemoryStateStore>,
) {
    let ((mut ctx, _, shutdown_tx), store) = make_stored_ctx("acc");
    let (boundary_tx, boundary_rx) = mpsc::channel(1);
    ctx.output = BoundarySender::new(boundary_tx, SourceName::new("acc"));
    ((ctx, boundary_rx, shutdown_tx), store)
}

/// The polling, batch and state runtimes end at shutdown while the channel of
/// the reactor is full. Only an event that the store keeps counts as taken.
#[tokio::test]
async fn test_each_runtime_with_a_full_boundary_channel_ends_at_shutdown() {
    struct NoPoll;
    #[async_trait::async_trait]
    impl PollingAccumulator for NoPoll {
        type Output = serde_json::Value;
        async fn poll(&mut self) -> Option<serde_json::Value> {
            None
        }
        fn interval(&self) -> std::time::Duration {
            std::time::Duration::from_secs(3600)
        }
    }
    struct First;
    impl BatchAccumulator for First {
        type Output = Vec<u8>;
        fn process_batch(&mut self, mut events: Vec<Vec<u8>>) -> Option<Vec<u8>> {
            events.pop()
        }
    }

    // The second event waits for room. The batch and the state keep it in the
    // store, the polling accumulator does not.
    for (kind, taken) in [("polling", 1), ("batch", 2), ("state", 2)] {
        let ((ctx, boundary_rx, shutdown_tx), store) = make_full_ctx();
        let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(8);
        let (_flush_tx, flush_rx) = flush_signal();
        let runtime = match kind {
            "polling" => tokio::spawn(polling_accumulator_runtime(NoPoll, ctx, socket_rx)),
            "batch" => tokio::spawn(batch_accumulator_runtime(
                First,
                ctx,
                socket_rx,
                flush_rx,
                BatchAccumulatorConfig {
                    flush_interval: None,
                    max_buffer_size: Some(1),
                },
            )),
            _ => tokio::spawn(state_accumulator_runtime(
                StateAccumulator::<serde_json::Value>::new(5),
                ctx,
                socket_rx,
            )),
        };
        for _ in 0..2 {
            socket_tx.send(b"1".to_vec()).await.unwrap();
        }
        while boundary_rx.is_empty() || socket_tx.capacity() < 8 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(LIMIT, runtime)
            .await
            .unwrap_or_else(|_| panic!("the {kind} runtime ends"))
            .unwrap();
        assert_eq!(
            store.consumed().get("acc").copied().unwrap_or(0),
            taken,
            "{kind}"
        );
    }
}

/// CLOACINA-T-1792: the snapshot of a batch accumulator keeps a sent batch
/// until the reactor answers its barrier. A batch that the reactor did not
/// store leaves the snapshot with the next batch that it stores.
#[tokio::test]
async fn test_a_sent_batch_stays_in_the_snapshot_until_the_reactor_stores_it() {
    struct All;
    impl BatchAccumulator for All {
        type Output = Vec<Vec<u8>>;
        fn process_batch(&mut self, events: Vec<Vec<u8>>) -> Option<Vec<Vec<u8>>> {
            Some(events)
        }
    }
    async fn snapshot_is(handle: &CheckpointHandle, expected: &[u8]) {
        let expected: Vec<Vec<u8>> = expected.iter().map(|e| vec![*e]).collect();
        let mut last = None;
        for _ in 0..100 {
            last = handle.load::<Vec<Vec<u8>>>().await.unwrap();
            if last.as_ref() == Some(&expected) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the snapshot is {last:?}, not {expected:?}");
    }

    let ((mut ctx, _, shutdown_tx), _store) = make_stored_ctx("acc");
    let barriers = PersistBarriers::default();
    let (boundary_tx, mut boundary_rx) = mpsc::channel(10);
    ctx.output = BoundarySender::with_freshness(
        boundary_tx,
        SourceName::new("acc"),
        FreshnessHandle::of_reactor(barriers.clone()),
    );
    let stored = ctx.checkpoint.clone().unwrap();
    let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(8);
    let (_flush_tx, flush_rx) = flush_signal();
    let runtime = tokio::spawn(batch_accumulator_runtime(
        All,
        ctx,
        socket_rx,
        flush_rx,
        BatchAccumulatorConfig {
            flush_interval: None,
            max_buffer_size: Some(1),
        },
    ));
    let answer = || barriers.lock().unwrap().pop_front().expect("one waiter");

    for event in [1, 2] {
        socket_tx.send(vec![event]).await.unwrap();
        next_boundary(&mut boundary_rx).await;
        let (source, _) = boundary_rx.recv().await.unwrap();
        assert_eq!(
            source.as_str(),
            crate::reactor::runtime::PERSIST_BARRIER_SOURCE
        );
    }
    snapshot_is(&stored, &[1, 2]).await;
    // The reactor cannot store the first batch, and stores the second.
    drop(answer());
    answer().send(()).unwrap();
    snapshot_is(&stored, &[1]).await;
    socket_tx.send(vec![3]).await.unwrap();
    next_boundary(&mut boundary_rx).await;
    snapshot_is(&stored, &[1, 3]).await;
    answer().send(()).unwrap();
    snapshot_is(&stored, &[]).await;

    // A batch whose answer comes after the shutdown signal leaves it too.
    socket_tx.send(vec![4]).await.unwrap();
    next_boundary(&mut boundary_rx).await;
    next_boundary(&mut boundary_rx).await;
    snapshot_is(&stored, &[4]).await;
    shutdown_tx.send(true).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    answer().send(()).unwrap();
    runtime.await.unwrap();
    snapshot_is(&stored, &[]).await;
}

/// CLOACINA-T-1792: the shutdown signal comes while a batch waits for room in
/// the channel. The batch before it has its answer and leaves the snapshot.
#[tokio::test]
async fn test_a_stop_during_a_send_settles_the_batches_before_it() {
    struct First;
    impl BatchAccumulator for First {
        type Output = Vec<u8>;
        fn process_batch(&mut self, mut events: Vec<Vec<u8>>) -> Option<Vec<u8>> {
            events.pop()
        }
    }
    let ((mut ctx, _, shutdown_tx), _store) = make_stored_ctx("acc");
    let barriers = PersistBarriers::default();
    let (boundary_tx, _boundary_rx) = mpsc::channel(2);
    ctx.output = BoundarySender::with_freshness(
        boundary_tx,
        SourceName::new("acc"),
        FreshnessHandle::of_reactor(barriers.clone()),
    );
    let stored = ctx.checkpoint.clone().unwrap();
    let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(8);
    let (_flush_tx, flush_rx) = flush_signal();
    let runtime = tokio::spawn(batch_accumulator_runtime(
        First,
        ctx,
        socket_rx,
        flush_rx,
        BatchAccumulatorConfig {
            flush_interval: None,
            max_buffer_size: Some(1),
        },
    ));
    socket_tx.send(vec![1]).await.unwrap();
    socket_tx.send(vec![2]).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let answer = barriers.lock().unwrap().pop_front().expect("one waiter");
    answer.send(()).unwrap();
    shutdown_tx.send(true).unwrap();
    runtime.await.unwrap();
    assert_eq!(
        stored.load::<Vec<Vec<u8>>>().await.unwrap(),
        Some(vec![vec![2]])
    );
}

/// CLOACINA-T-1794: a stream source gets the count of an event when the stored
/// state of the reactor has it, and not before.
#[tokio::test]
async fn test_a_source_event_is_told_only_when_the_reactor_stored_it() {
    /// Event 0 gives no boundary. The save of the own state fails on event 9.
    struct Picky(u8);
    #[async_trait::async_trait]
    impl Accumulator for Picky {
        type Output = Vec<u8>;
        fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
            self.0 = event[0];
            (self.0 != 0).then_some(event)
        }
        async fn save_state(&mut self, _: &AccumulatorContext) -> Result<(), AccumulatorError> {
            match self.0 {
                9 => Err(AccumulatorError::Checkpoint("no".to_string())),
                _ => Ok(()),
            }
        }
    }
    /// Pushes what the test gives it. Keeps the count that it knew at its stop.
    struct FedSource {
        feed: mpsc::Receiver<u8>,
        ack: Arc<ToldAck>,
        at_stop: Arc<AtomicU64>,
    }
    #[async_trait::async_trait]
    impl EventSource for FedSource {
        async fn run(
            mut self,
            events: mpsc::Sender<Vec<u8>>,
            mut shutdown: watch::Receiver<bool>,
        ) -> Result<(), AccumulatorError> {
            loop {
                tokio::select! {
                    Some(event) = self.feed.recv() => {
                        let _ = events.send(vec![event]).await;
                    }
                    _ = shutdown.changed() => break,
                }
            }
            let told = self.ack.0.load(Ordering::SeqCst);
            self.at_stop.store(told, Ordering::SeqCst);
            Ok(())
        }
        fn ack(&self) -> Option<Arc<dyn SourceAck>> {
            Some(self.ack.clone())
        }
    }

    let (mut ctx, _, shutdown_tx) = make_state_ctx("acc");
    let store = Arc::new(crate::reactor::runtime::tests::RecordingStore::default());
    ctx.checkpoint = Some(CheckpointHandle::new(
        crate::reactor::state_store::StateHandle::new(store),
        "graph".to_string(),
        "acc".to_string(),
    ));
    let barriers = PersistBarriers::default();
    let (boundary_tx, _boundaries) = mpsc::channel(64);
    ctx.output = BoundarySender::with_freshness(
        boundary_tx,
        SourceName::new("acc"),
        FreshnessHandle::of_reactor(barriers.clone()),
    );
    let (feed, fed) = mpsc::channel(8);
    let (_socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(1);
    let told = Arc::new(ToldAck::default());
    let at_stop = Arc::new(AtomicU64::new(0));
    let runtime = tokio::spawn(accumulator_runtime_with_source(
        Picky(0),
        ctx,
        socket_rx,
        AccumulatorRuntimeConfig::default(),
        FedSource {
            feed: fed,
            ack: told.clone(),
            at_stop: at_stop.clone(),
        },
    ));
    let settle = || tokio::time::sleep(std::time::Duration::from_millis(50));
    let answer = || barriers.lock().unwrap().pop_front().expect("one waiter");
    let count = || told.0.load(Ordering::SeqCst);

    feed.send(1).await.unwrap();
    settle().await;
    assert_eq!(
        count(),
        0,
        "the reactor has the event, and did not store it"
    );
    answer().send(()).unwrap();
    settle().await;
    assert_eq!(count(), 1);

    // The write for event 2 fails. Event 3 has no boundary, and comes after.
    feed.send(2).await.unwrap();
    settle().await;
    drop(answer());
    settle().await;
    feed.send(0).await.unwrap();
    settle().await;
    assert_eq!(count(), 1);
    // The next stored state covers the three. Event 5 has no boundary.
    feed.send(4).await.unwrap();
    feed.send(0).await.unwrap();
    settle().await;
    assert_eq!(count(), 1);
    answer().send(()).unwrap();
    settle().await;
    assert_eq!(count(), 5);

    // The own state of the accumulator has event 6 only after the next save.
    feed.send(9).await.unwrap();
    settle().await;
    answer().send(()).unwrap();
    settle().await;
    assert_eq!(count(), 5);
    feed.send(7).await.unwrap();
    settle().await;
    answer().send(()).unwrap();
    settle().await;
    assert_eq!(count(), 7);

    // An answer after the shutdown signal still gets to the source.
    feed.send(8).await.unwrap();
    settle().await;
    shutdown_tx.send(true).unwrap();
    settle().await;
    answer().send(()).unwrap();
    runtime.await.unwrap();
    assert_eq!(at_stop.load(Ordering::SeqCst), 8);
}
