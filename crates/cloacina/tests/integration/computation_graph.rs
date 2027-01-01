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

//! End-to-end tests for the `#[computation_graph]` macro.
//!
//! These tests verify that the macro correctly parses topology, validates the
//! graph, and generates a callable async function that routes data correctly.

use cloacina::computation_graph::types::{GraphResult, InputCache, SourceName, serialize};
use serde::{Deserialize, Serialize};

// --- Test boundary types ---

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlphaData {
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessedData {
    pub result: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputConfirmation {
    pub published: bool,
    pub value: f64,
}

// =============================================================================
// Test 1: Linear chain (A -> B -> C)
// =============================================================================

#[cloacina_macros::reactor(
    name = "linear_chain_reactor",
    accumulators = [alpha],
    criteria = when_any(alpha),
)]
pub struct LinearChainReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("linear_chain_reactor"),
    graph = {
        entry(alpha) -> process,
        process -> output,
    }
)]
pub mod linear_chain {
    use super::*;

    pub async fn entry(alpha: Option<&AlphaData>) -> ProcessedData {
        let a = alpha.unwrap();
        ProcessedData {
            result: a.value * 2.0,
        }
    }

    pub async fn process(input: &ProcessedData) -> ProcessedData {
        ProcessedData {
            result: input.result + 10.0,
        }
    }

    pub async fn output(input: &ProcessedData) -> OutputConfirmation {
        OutputConfirmation {
            published: true,
            value: input.result,
        }
    }
}

#[tokio::test]
async fn test_linear_chain() {
    let mut cache = InputCache::new();
    cache.update(
        SourceName::new("alpha"),
        serialize(&AlphaData { value: 5.0 }).unwrap(),
    );

    let result: GraphResult = linear_chain_compiled(&cache).await;
    assert!(result.is_completed());
}

// =============================================================================
// Test 2: Enum routing (A => { X -> B, Y -> C })
// =============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BetaData {
    pub estimate: f64,
}

#[cloacina_macros::reactor(
    name = "routing_decision_reactor",
    accumulators = [alpha, beta],
    criteria = when_any(alpha, beta),
)]
pub struct RoutingDecisionReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("routing_decision_reactor"),
    graph = {
        decision(alpha, beta) => {
            Signal -> signal_handler,
            NoAction -> audit_logger,
        },
    }
)]
pub mod routing_graph {
    use super::*;

    #[derive(Debug, Clone)]
    pub enum DecisionOutcome {
        Signal(SignalData),
        NoAction(NoActionReason),
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct SignalData {
        pub output: f64,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct NoActionReason {
        pub reason: String,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct AuditRecord {
        pub logged: bool,
    }

    pub async fn decision(alpha: Option<&AlphaData>, beta: Option<&BetaData>) -> DecisionOutcome {
        let a = alpha.map(|a| a.value).unwrap_or(0.0);
        let b = beta.map(|b| b.estimate).unwrap_or(0.0);
        if a + b > 10.0 {
            DecisionOutcome::Signal(SignalData { output: a + b })
        } else {
            DecisionOutcome::NoAction(NoActionReason {
                reason: "below threshold".to_string(),
            })
        }
    }

    pub async fn signal_handler(signal: &SignalData) -> OutputConfirmation {
        OutputConfirmation {
            published: true,
            value: signal.output,
        }
    }

    pub async fn audit_logger(reason: &NoActionReason) -> AuditRecord {
        AuditRecord {
            logged: !reason.reason.is_empty(),
        }
    }
}

#[tokio::test]
async fn test_routing_signal_path() {
    let mut cache = InputCache::new();
    cache.update(
        SourceName::new("alpha"),
        serialize(&AlphaData { value: 8.0 }).unwrap(),
    );
    cache.update(
        SourceName::new("beta"),
        serialize(&BetaData { estimate: 5.0 }).unwrap(),
    );

    let result: GraphResult = routing_graph_compiled(&cache).await;
    assert!(result.is_completed());
}

#[tokio::test]
async fn test_routing_no_action_path() {
    let mut cache = InputCache::new();
    cache.update(
        SourceName::new("alpha"),
        serialize(&AlphaData { value: 2.0 }).unwrap(),
    );
    cache.update(
        SourceName::new("beta"),
        serialize(&BetaData { estimate: 1.0 }).unwrap(),
    );

    let result: GraphResult = routing_graph_compiled(&cache).await;
    assert!(result.is_completed());
}

// =============================================================================
// CLOACINA-T-1592: chains after a route, a route in a route, and a node of a
// route that also uses a node outside the routes
// =============================================================================

#[cloacina_macros::computation_graph(
    trigger = reactor("t1592_reactor"),
    graph = {
        decide(alpha) => {
            High -> high,
            Low -> low,
        },
        base(alpha) -> scale,
        high -> scale,
        scale -> size,
        size => {
            Big -> big,
            Small -> small,
        },
        big -> report,
    }
)]
pub mod t1592_graph {
    use super::*;

    pub enum Decision {
        High(f64),
        Low(f64),
    }

    pub enum Size {
        Big(f64),
        Small(f64),
    }

    pub async fn decide(alpha: Option<&AlphaData>) -> Decision {
        match alpha.map_or(0.0, |a| a.value) {
            value if value > 10.0 => Decision::High(value),
            value => Decision::Low(value),
        }
    }

    pub async fn base(_alpha: Option<&AlphaData>) -> f64 {
        100.0
    }

    pub async fn high(value: &f64) -> f64 {
        value + 1.0
    }

    pub async fn low(value: &f64) -> f64 {
        *value
    }

    pub async fn scale(base: &f64, high: &f64) -> f64 {
        base * high
    }

    pub async fn size(value: &f64) -> Size {
        if *value > 5000.0 {
            Size::Big(*value)
        } else {
            Size::Small(*value)
        }
    }

    pub async fn big(value: &f64) -> f64 {
        *value
    }

    pub async fn small(value: &f64) -> f64 {
        *value
    }

    pub async fn report(value: &f64) -> String {
        format!("big {value}")
    }
}

#[tokio::test]
async fn a_chain_after_a_route_runs_only_when_its_route_is_taken() {
    for (alpha, terminal, output) in [
        (4.0, "low", serde_json::json!(4.0)),
        (20.0, "small", serde_json::json!(2100.0)),
        (99.0, "report", serde_json::json!("big 10000")),
    ] {
        let mut cache = InputCache::new();
        cache.update(
            SourceName::new("alpha"),
            serialize(&AlphaData { value: alpha }).unwrap(),
        );
        let GraphResult::Completed {
            outputs_json,
            terminal_names,
            ..
        } = t1592_graph_compiled(&cache).await
        else {
            panic!("the graph must complete for {alpha}");
        };
        assert_eq!(terminal_names, [terminal]);
        assert_eq!(outputs_json, [output]);
    }
}

// =============================================================================
// Test 4: End-to-end — Accumulator → Reactor → Compiled Graph
// =============================================================================

use cloacina::accumulator::{
    AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender, accumulator_runtime,
    shutdown_signal,
};
use cloacina::reactor::runtime::{CompiledGraphFn, InputStrategy, ReactionMode, ReactorRuntime};
use std::sync::Arc;

struct TestPassthroughAccumulator;

#[async_trait::async_trait]
impl cloacina::accumulator::Accumulator for TestPassthroughAccumulator {
    type Output = AlphaData;

    fn process(&mut self, event: Vec<u8>) -> Option<AlphaData> {
        serde_json::from_slice(&event).ok()
    }
}

#[tokio::test]
async fn test_end_to_end_accumulator_reactor_graph() {
    let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(10);
    let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(10);
    let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    let acc_sender = BoundarySender::new(boundary_tx, SourceName::new("alpha"));
    let acc_ctx = AccumulatorContext {
        output: acc_sender,
        name: "alpha".to_string(),
        shutdown: shutdown_rx.clone(),
        checkpoint: None,
        health: None,
    };

    let acc_handle = tokio::spawn(accumulator_runtime(
        TestPassthroughAccumulator,
        acc_ctx,
        socket_rx,
        AccumulatorRuntimeConfig::default(),
    ));

    let fire_count = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let fire_count_inner = fire_count.clone();

    let last_output: Arc<tokio::sync::Mutex<Option<OutputConfirmation>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    let last_output_inner = last_output.clone();

    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = fire_count_inner.clone();
        let lo = last_output_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let result = linear_chain_compiled(&cache).await;
            let captured = if let GraphResult::Completed { outputs, .. } = &result {
                outputs
                    .iter()
                    .find_map(|o| o.downcast_ref::<OutputConfirmation>().cloned())
            } else {
                None
            };
            if let Some(c) = captured {
                *lo.lock().await = Some(c);
            }
            result
        })
    });

    let reactor = ReactorRuntime::new(
        graph_fn,
        ReactionMode::WhenAny,
        InputStrategy::Latest,
        boundary_rx,
        manual_rx,
        shutdown_rx,
    );

    let reactor_handle = tokio::spawn(reactor.run());

    // Push event into accumulator socket → accumulator processes → boundary to reactor → graph fires
    let event = AlphaData { value: 7.0 };
    socket_tx
        .send(serde_json::to_vec(&event).unwrap())
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "graph should have fired once"
    );

    // Verify actual output: entry(7.0) → 7.0*2=14.0, process(14.0) → 14.0+10=24.0, output → {published: true, value: 24.0}
    {
        let output = last_output.lock().await;
        let confirm = output
            .as_ref()
            .expect("should have captured terminal output");
        assert!(confirm.published);
        assert_eq!(confirm.value, 24.0);
    }

    // Push again — fires again with different value
    socket_tx
        .send(serde_json::to_vec(&AlphaData { value: 99.0 }).unwrap())
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "graph should have fired twice"
    );

    // Verify second output: entry(99.0) → 99.0*2=198.0, process(198.0) → 198.0+10=208.0
    {
        let output = last_output.lock().await;
        let confirm = output.as_ref().unwrap();
        assert!(confirm.published);
        assert_eq!(confirm.value, 208.0);
    }

    shutdown_tx.send(true).unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), acc_handle).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), reactor_handle).await;
}

// =============================================================================
// Test 5: ComputationGraphScheduler — load graph, push via registry, verify fire
// =============================================================================

use cloacina::computation_graph::scheduler::{
    AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
    ComputationGraphDeclaration, ComputationGraphScheduler, ReactorDeclaration,
};
use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
use cloacina::tenant_scope::TenantScope;
use tokio::sync::mpsc as tokio_mpsc;
use tokio::task::JoinHandle;

struct TestAccumulatorFactory;

impl AccumulatorFactory for TestAccumulatorFactory {
    fn spawn(
        &self,
        name: String,
        boundary_tx: tokio_mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: tokio::sync::watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (tokio_mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = tokio_mpsc::channel(64);

        struct Passthrough;

        #[async_trait::async_trait]
        impl cloacina::accumulator::Accumulator for Passthrough {
            type Output = AlphaData;
            fn process(&mut self, event: Vec<u8>) -> Option<AlphaData> {
                serde_json::from_slice(&event).ok()
            }
        }

        let sender = BoundarySender::new(boundary_tx, SourceName::new(&name));
        let ctx = AccumulatorContext {
            output: sender,
            name: name.clone(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: config.health_tx,
        };

        let handle = tokio::spawn(accumulator_runtime(
            Passthrough,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));

        (socket_tx, handle)
    }
}

#[tokio::test]
async fn test_computation_graph_scheduler_end_to_end() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let fire_count = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let fire_count_inner = fire_count.clone();

    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = fire_count_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            linear_chain_compiled(&cache).await
        })
    });

    let decl = ComputationGraphDeclaration {
        name: "scheduler_test".to_string(),
        accumulators: vec![AccumulatorDeclaration {
            name: "alpha".to_string(),
            factory: Arc::new(TestAccumulatorFactory),
        }],
        reactor: ReactorDeclaration {
            criteria: ReactionMode::WhenAny,
            strategy: InputStrategy::Latest,
            graph_fn,
            constructor: None,
        },
        tenant_id: None,
        reactor_name: None,
        topology: None,
    };

    scheduler.load_graph(decl).await.unwrap();

    // Push event via registry (simulates WebSocket push)
    let event = AlphaData { value: 5.0 };
    registry
        .send_to_accumulator_waiting(
            "alpha",
            EndpointScope::untenanted(),
            serde_json::to_vec(&event).unwrap(),
        )
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "graph should have fired via scheduler"
    );

    // Verify reactor is listed
    let graphs = scheduler.list_graphs().await;
    assert_eq!(graphs.len(), 1);
    assert_eq!(graphs[0].name, "scheduler_test");
    assert!(!graphs[0].paused);

    // Pause the reactor via handle
    let handle = registry
        .get_reactor_handle("scheduler_test", EndpointScope::untenanted())
        .await
        .unwrap();
    handle.pause();
    assert!(handle.is_paused());

    // Push again — reactor is paused, should NOT fire
    registry
        .send_to_accumulator_waiting(
            "alpha",
            EndpointScope::untenanted(),
            serde_json::to_vec(&AlphaData { value: 10.0 }).unwrap(),
        )
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "graph should NOT have fired while paused"
    );

    // Resume and force-fire
    handle.resume();
    use cloacina::reactor::runtime::ManualCommand;
    registry
        .send_to_reactor(
            "scheduler_test",
            EndpointScope::untenanted(),
            ManualCommand::ForceFire,
        )
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "graph should have fired after resume + force-fire"
    );

    // Unload
    scheduler
        .unload_graph("scheduler_test", TenantScope::untenanted())
        .await
        .unwrap();

    // Registry should be empty
    assert!(registry.list_reactors().await.is_empty());
    assert_eq!(
        registry
            .accumulator_count("alpha", EndpointScope::untenanted())
            .await,
        0
    );
}

// =============================================================================
// Test 6: Polling accumulator → reactor → compiled graph
// =============================================================================

use cloacina::accumulator::PollingAccumulator;
use cloacina::accumulator::polling_accumulator_runtime;

struct TestPoller {
    value: f64,
}

#[async_trait::async_trait]
impl PollingAccumulator for TestPoller {
    type Output = AlphaData;

    async fn poll(&mut self) -> Option<AlphaData> {
        self.value += 1.0;
        if self.value <= 3.0 {
            Some(AlphaData { value: self.value })
        } else {
            None // stop producing after 3 polls
        }
    }

    fn interval(&self) -> std::time::Duration {
        std::time::Duration::from_millis(50)
    }
}

#[tokio::test]
async fn test_polling_accumulator_to_reactor() {
    let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(10);
    let (_socket_tx, socket_rx) = tokio::sync::mpsc::channel(10);
    let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    let sender = BoundarySender::new(boundary_tx, SourceName::new("alpha"));
    let ctx = AccumulatorContext {
        output: sender,
        name: "alpha".to_string(),
        shutdown: shutdown_rx.clone(),
        checkpoint: None,
        health: None,
    };

    let _poll_handle = tokio::spawn(polling_accumulator_runtime(
        TestPoller { value: 0.0 },
        ctx,
        socket_rx,
    ));

    let fire_count = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let fc = fire_count.clone();

    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = fc.clone();
        Box::pin(async move {
            fc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            linear_chain_compiled(&cache).await
        })
    });

    let reactor = ReactorRuntime::new(
        graph_fn,
        ReactionMode::WhenAny,
        InputStrategy::Latest,
        boundary_rx,
        manual_rx,
        shutdown_rx,
    );
    let _reactor_handle = tokio::spawn(reactor.run());

    // Wait for 3 polls (50ms each + first tick skip = ~200ms)
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    assert!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst) >= 3,
        "polling accumulator should have fired graph at least 3 times, got {}",
        fire_count.load(std::sync::atomic::Ordering::SeqCst)
    );

    shutdown_tx.send(true).unwrap();
}

// =============================================================================
// Test 7: Batch accumulator → reactor → compiled graph
// =============================================================================

use cloacina::accumulator::BatchAccumulator;
use cloacina::accumulator::{BatchAccumulatorConfig, batch_accumulator_runtime, flush_signal};

struct TestBatcher;

#[async_trait::async_trait]
impl BatchAccumulator for TestBatcher {
    type Output = AlphaData;

    fn process_batch(&mut self, events: Vec<Vec<u8>>) -> Option<AlphaData> {
        let parsed: Vec<AlphaData> = events
            .iter()
            .filter_map(|raw| serde_json::from_slice(raw).ok())
            .collect();
        let sum: f64 = parsed.iter().map(|e| e.value).sum();
        Some(AlphaData { value: sum })
    }
}

#[tokio::test]
async fn test_batch_accumulator_to_reactor() {
    let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(10);
    let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(10);
    let (flush_tx, flush_rx) = flush_signal();
    let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    let sender = BoundarySender::new(boundary_tx, SourceName::new("alpha"));
    let ctx = AccumulatorContext {
        output: sender,
        name: "alpha".to_string(),
        shutdown: shutdown_rx.clone(),
        checkpoint: None,
        health: None,
    };

    let config = BatchAccumulatorConfig::default(); // flush via signal, not timer

    let _batch_handle = tokio::spawn(batch_accumulator_runtime(
        TestBatcher,
        ctx,
        socket_rx,
        flush_rx,
        config,
    ));

    let fire_count = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let fc = fire_count.clone();

    let last_output: Arc<tokio::sync::Mutex<Option<OutputConfirmation>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    let lo = last_output.clone();

    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = fc.clone();
        let lo = lo.clone();
        Box::pin(async move {
            fc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let result = linear_chain_compiled(&cache).await;
            let captured = if let GraphResult::Completed { outputs, .. } = &result {
                outputs
                    .iter()
                    .find_map(|o| o.downcast_ref::<OutputConfirmation>().cloned())
            } else {
                None
            };
            if let Some(c) = captured {
                *lo.lock().await = Some(c);
            }
            result
        })
    });

    let reactor = ReactorRuntime::new(
        graph_fn,
        ReactionMode::WhenAny,
        InputStrategy::Latest,
        boundary_rx,
        manual_rx,
        shutdown_rx,
    );
    let _reactor_handle = tokio::spawn(reactor.run());

    // Push 5 events quickly
    for v in [1.0, 2.0, 3.0, 4.0, 5.0] {
        socket_tx
            .send(serde_json::to_vec(&AlphaData { value: v }).unwrap())
            .await
            .unwrap();
    }

    // Let events buffer, then send flush signal
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    flush_tx.send(()).await.unwrap();

    // Wait for flush + processing
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Batch sums to 15.0 → entry doubles to 30.0 → process adds 10 → 40.0
    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "batch should produce exactly one boundary → one fire"
    );

    let output = last_output.lock().await;
    let confirm = output.as_ref().expect("should have terminal output");
    assert!(confirm.published);
    assert_eq!(confirm.value, 40.0); // (15.0 * 2) + 10 = 40.0

    shutdown_tx.send(true).unwrap();
}

// =============================================================================
// Test 8: WhenAll reaction criteria — waits until all sources emit
// =============================================================================

#[cloacina_macros::reactor(
    name = "when_all_graph_reactor",
    accumulators = [alpha, beta],
    criteria = when_all(alpha, beta),
)]
pub struct WhenAllGraphReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("when_all_graph_reactor"),
    graph = {
        combine(alpha, beta) -> output,
    }
)]
pub mod when_all_graph {
    use super::*;

    pub async fn combine(alpha: Option<&AlphaData>, beta: Option<&BetaData>) -> ProcessedData {
        let a = alpha.map(|a| a.value).unwrap_or(0.0);
        let b = beta.map(|b| b.estimate).unwrap_or(0.0);
        ProcessedData { result: a + b }
    }

    pub async fn output(input: &ProcessedData) -> OutputConfirmation {
        OutputConfirmation {
            published: true,
            value: input.result,
        }
    }
}

#[tokio::test]
async fn test_when_all_waits_for_both_sources() {
    let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(10);
    let (alpha_tx, alpha_rx) = tokio::sync::mpsc::channel(10);
    let (beta_tx, beta_rx) = tokio::sync::mpsc::channel(10);
    let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    // Spawn alpha accumulator
    let alpha_sender = BoundarySender::new(boundary_tx.clone(), SourceName::new("alpha"));
    let _alpha_handle = tokio::spawn(accumulator_runtime(
        TestPassthroughAccumulator,
        AccumulatorContext {
            output: alpha_sender,
            name: "alpha".to_string(),
            shutdown: shutdown_rx.clone(),
            checkpoint: None,
            health: None,
        },
        alpha_rx,
        AccumulatorRuntimeConfig::default(),
    ));

    // Spawn beta accumulator (reuse passthrough pattern with BetaData)
    struct BetaPassthrough;
    #[async_trait::async_trait]
    impl cloacina::accumulator::Accumulator for BetaPassthrough {
        type Output = BetaData;
        fn process(&mut self, event: Vec<u8>) -> Option<BetaData> {
            serde_json::from_slice(&event).ok()
        }
    }

    let beta_sender = BoundarySender::new(boundary_tx, SourceName::new("beta"));
    let _beta_handle = tokio::spawn(accumulator_runtime(
        BetaPassthrough,
        AccumulatorContext {
            output: beta_sender,
            name: "beta".to_string(),
            shutdown: shutdown_rx.clone(),
            checkpoint: None,
            health: None,
        },
        beta_rx,
        AccumulatorRuntimeConfig::default(),
    ));

    // Reactor with WhenAll + expected sources
    let fire_count = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let fc = fire_count.clone();

    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = fc.clone();
        Box::pin(async move {
            fc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            when_all_graph_compiled(&cache).await
        })
    });

    let reactor = ReactorRuntime::new(
        graph_fn,
        ReactionMode::WhenAll,
        InputStrategy::Latest,
        boundary_rx,
        manual_rx,
        shutdown_rx,
    )
    .with_expected_sources(vec![SourceName::new("alpha"), SourceName::new("beta")]);

    let _reactor_handle = tokio::spawn(reactor.run());

    // Push alpha only — should NOT fire (WhenAll requires both)
    alpha_tx
        .send(serde_json::to_vec(&AlphaData { value: 10.0 }).unwrap())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "should NOT fire with only alpha"
    );

    // Push beta — now both dirty → should fire
    beta_tx
        .send(serde_json::to_vec(&BetaData { estimate: 5.0 }).unwrap())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "should fire once when both sources have emitted"
    );

    // Push alpha again — only alpha dirty → should NOT fire
    alpha_tx
        .send(serde_json::to_vec(&AlphaData { value: 20.0 }).unwrap())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "should NOT fire with only alpha dirty after clear"
    );

    // Push beta again — both dirty again → fires
    beta_tx
        .send(serde_json::to_vec(&BetaData { estimate: 15.0 }).unwrap())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        fire_count.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "should fire again when both sources emit again"
    );

    shutdown_tx.send(true).unwrap();
}

// =============================================================================
// Test 9: Sequential input strategy — every boundary fires separately
// =============================================================================

#[tokio::test]
async fn test_sequential_input_strategy() {
    let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(32);
    let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(32);
    let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    let acc_sender = BoundarySender::new(boundary_tx, SourceName::new("alpha"));
    let acc_ctx = AccumulatorContext {
        output: acc_sender,
        name: "alpha".to_string(),
        shutdown: shutdown_rx.clone(),
        checkpoint: None,
        health: None,
    };

    let _acc_handle = tokio::spawn(accumulator_runtime(
        TestPassthroughAccumulator,
        acc_ctx,
        socket_rx,
        AccumulatorRuntimeConfig::default(),
    ));

    // Track each execution's output value
    let output_values: Arc<tokio::sync::Mutex<Vec<f64>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let ov = output_values.clone();

    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let ov = ov.clone();
        Box::pin(async move {
            let result = linear_chain_compiled(&cache).await;
            let captured = if let GraphResult::Completed { ref outputs, .. } = result {
                outputs
                    .iter()
                    .find_map(|o| o.downcast_ref::<OutputConfirmation>().map(|c| c.value))
            } else {
                None
            };
            if let Some(val) = captured {
                ov.lock().await.push(val);
            }
            result
        })
    });

    let reactor = ReactorRuntime::new(
        graph_fn,
        ReactionMode::WhenAny,
        InputStrategy::Sequential,
        boundary_rx,
        manual_rx,
        shutdown_rx,
    );
    let _reactor_handle = tokio::spawn(reactor.run());

    // Push 5 events rapidly — with Sequential, each should fire separately
    for v in [1.0, 2.0, 3.0, 4.0, 5.0] {
        socket_tx
            .send(serde_json::to_vec(&AlphaData { value: v }).unwrap())
            .await
            .unwrap();
    }

    // Wait for all 5 to process
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let results = output_values.lock().await;
    assert_eq!(
        results.len(),
        5,
        "Sequential should fire 5 times for 5 boundaries, got {}",
        results.len()
    );

    // Verify order preserved: entry doubles, process adds 10
    // 1.0 → 2.0 → 12.0, 2.0 → 4.0 → 14.0, etc.
    assert_eq!(results[0], 12.0);
    assert_eq!(results[1], 14.0);
    assert_eq!(results[2], 16.0);
    assert_eq!(results[3], 18.0);
    assert_eq!(results[4], 20.0);

    shutdown_tx.send(true).unwrap();
}

// =============================================================================
// Resilience Tests (CLOACINA-T-0414)
// These tests use SQLite for the DAL, so they require the sqlite feature.
// =============================================================================
#[cfg(feature = "sqlite")]
mod resilience_tests {
    use super::*;

    /// Decode a state-accumulator boundary payload. State accumulators emit the
    /// window as JSON (`state_window_frame`), which `BoundarySender::send` then
    /// wraps with `types::serialize` — so a received boundary is two layers:
    /// the `types` envelope around the JSON bytes. Peel both.
    fn decode_state_window<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<Vec<T>, String> {
        let json: Vec<u8> = cloacina::computation_graph::types::deserialize(bytes)
            .map_err(|e| format!("envelope decode: {e}"))?;
        serde_json::from_slice(&json).map_err(|e| format!("json decode: {e}"))
    }

    /// Helper: create a SQLite DAL for testing.
    async fn test_dal() -> cloacina::dal::unified::DAL {
        let db = cloacina::database::test_database().await;
        cloacina::dal::unified::DAL::new(db)
    }

    #[tokio::test]
    async fn test_boundary_sender_sequence_numbers() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);
        let sender = cloacina::accumulator::BoundarySender::new(tx, SourceName::new("test"));

        assert_eq!(sender.sequence_number(), 0);

        sender.send(&AlphaData { value: 1.0 }).await.unwrap();
        assert_eq!(sender.sequence_number(), 1);

        sender.send(&AlphaData { value: 2.0 }).await.unwrap();
        assert_eq!(sender.sequence_number(), 2);

        // Drain the channel
        let _ = rx.recv().await;
        let _ = rx.recv().await;
    }

    #[tokio::test]
    async fn test_boundary_sender_with_sequence_recovery() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);
        let sender =
            cloacina::accumulator::BoundarySender::with_sequence(tx, SourceName::new("test"), 42);

        assert_eq!(sender.sequence_number(), 42);

        sender.send(&AlphaData { value: 1.0 }).await.unwrap();
        assert_eq!(sender.sequence_number(), 43);

        let _ = rx.recv().await;
    }

    #[tokio::test]
    async fn test_accumulator_health_channel() {
        use cloacina::accumulator::{AccumulatorHealth, health_channel};

        let (tx, rx) = health_channel();

        // Initial state is Starting
        assert_eq!(*rx.borrow(), AccumulatorHealth::Starting);

        // Transition to Live
        tx.send(AccumulatorHealth::Live).unwrap();
        assert_eq!(*rx.borrow(), AccumulatorHealth::Live);

        // Transition to Disconnected
        tx.send(AccumulatorHealth::Disconnected).unwrap();
        assert_eq!(*rx.borrow(), AccumulatorHealth::Disconnected);

        // Back to Live
        tx.send(AccumulatorHealth::Live).unwrap();
        assert_eq!(*rx.borrow(), AccumulatorHealth::Live);
    }

    #[tokio::test]
    async fn test_checkpoint_dal_round_trip() {
        let dal = test_dal().await;

        // Save a checkpoint
        dal.checkpoint()
            .save_checkpoint("test_graph", "alpha", b"hello world".to_vec())
            .await
            .unwrap();

        // Load it back
        let loaded = dal
            .checkpoint()
            .load_checkpoint("test_graph", "alpha")
            .await
            .unwrap();
        assert_eq!(loaded, Some(b"hello world".to_vec()));

        // Non-existent returns None
        let missing = dal
            .checkpoint()
            .load_checkpoint("test_graph", "nonexistent")
            .await
            .unwrap();
        assert_eq!(missing, None);
    }

    #[tokio::test]
    async fn test_checkpoint_dal_upsert() {
        let dal = test_dal().await;

        // Save initial
        dal.checkpoint()
            .save_checkpoint("g", "a", b"v1".to_vec())
            .await
            .unwrap();

        // Upsert with new data
        dal.checkpoint()
            .save_checkpoint("g", "a", b"v2".to_vec())
            .await
            .unwrap();

        // Should get v2
        let loaded = dal.checkpoint().load_checkpoint("g", "a").await.unwrap();
        assert_eq!(loaded, Some(b"v2".to_vec()));
    }

    #[tokio::test]
    async fn test_boundary_dal_with_sequence() {
        let dal = test_dal().await;

        // Save boundary with sequence 5
        dal.checkpoint()
            .save_boundary("g", "alpha", b"data1".to_vec(), 5)
            .await
            .unwrap();

        let loaded = dal.checkpoint().load_boundary("g", "alpha").await.unwrap();
        assert_eq!(loaded, Some((b"data1".to_vec(), 5)));

        // Upsert with higher sequence
        dal.checkpoint()
            .save_boundary("g", "alpha", b"data2".to_vec(), 10)
            .await
            .unwrap();

        let loaded = dal.checkpoint().load_boundary("g", "alpha").await.unwrap();
        assert_eq!(loaded, Some((b"data2".to_vec(), 10)));
    }

    #[tokio::test]
    async fn test_reactor_state_dal_round_trip() {
        let dal = test_dal().await;

        // Save reactor state
        dal.checkpoint()
            .save_reactor_state("test_graph", b"cache".to_vec(), b"flags".to_vec(), None)
            .await
            .unwrap();

        let loaded = dal
            .checkpoint()
            .load_reactor_state("test_graph")
            .await
            .unwrap();
        assert!(loaded.is_some());
        let (cache, flags, queue) = loaded.unwrap();
        assert_eq!(cache, b"cache");
        assert_eq!(flags, b"flags");
        assert_eq!(queue, None);
    }

    #[tokio::test]
    async fn test_reactor_state_dal_with_sequential_queue() {
        let dal = test_dal().await;

        dal.checkpoint()
            .save_reactor_state(
                "g",
                b"cache".to_vec(),
                b"flags".to_vec(),
                Some(b"queue_data".to_vec()),
            )
            .await
            .unwrap();

        let loaded = dal.checkpoint().load_reactor_state("g").await.unwrap();
        let (_, _, queue) = loaded.unwrap();
        assert_eq!(queue, Some(b"queue_data".to_vec()));
    }

    #[tokio::test]
    async fn test_state_buffer_dal_round_trip() {
        let dal = test_dal().await;

        dal.checkpoint()
            .save_state_buffer("g", "prev_outputs", b"[1,2,3]".to_vec(), 10)
            .await
            .unwrap();

        let loaded = dal
            .checkpoint()
            .load_state_buffer("g", "prev_outputs")
            .await
            .unwrap();
        assert_eq!(loaded, Some((b"[1,2,3]".to_vec(), 10)));
    }

    #[tokio::test]
    async fn test_checkpoint_handle_typed_round_trip() {
        let dal = test_dal().await;

        let handle = cloacina::accumulator::CheckpointHandle::new(
            dal,
            "test_graph".to_string(),
            "alpha".to_string(),
        );

        // Save a typed value
        let value = AlphaData { value: 42.0 };
        handle.save(&value).await.unwrap();

        // Load it back with correct type
        let loaded: Option<AlphaData> = handle.load().await.unwrap();
        assert_eq!(loaded, Some(AlphaData { value: 42.0 }));
    }

    #[tokio::test]
    async fn test_checkpoint_handle_load_empty() {
        let dal = test_dal().await;

        let handle = cloacina::accumulator::CheckpointHandle::new(
            dal,
            "test_graph".to_string(),
            "nonexistent".to_string(),
        );

        let loaded: Option<AlphaData> = handle.load().await.unwrap();
        assert_eq!(loaded, None);
    }

    // =============================================================================
    // CLOACINA-T-0421: End-to-end resilience validation tests
    // =============================================================================

    use cloacina::accumulator::{AccumulatorHealth, CheckpointHandle, health_channel};
    use cloacina::reactor::runtime::{ReactorHealth, reactor_health_channel};

    /// Test: Reactor cache persists to DAL and survives restart.
    ///
    /// Pushes events through an accumulator → reactor with DAL wired → verifies
    /// the reactor persists its cache → creates a new reactor with the same DAL →
    /// verifies the cache is restored and the graph can fire with restored state.
    #[tokio::test]
    async fn test_reactor_cache_recovery_across_restart() {
        let dal = test_dal().await;

        // --- First run: push events, reactor persists cache ---
        let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(10);
        let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(10);
        let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let acc_sender = BoundarySender::new(boundary_tx, SourceName::new("alpha"));
        let acc_ctx = AccumulatorContext {
            output: acc_sender,
            name: "alpha".to_string(),
            shutdown: shutdown_rx.clone(),
            checkpoint: Some(CheckpointHandle::new(
                dal.clone(),
                "recovery_test".to_string(),
                "alpha".to_string(),
            )),
            health: None,
        };

        let _acc_handle = tokio::spawn(accumulator_runtime(
            TestPassthroughAccumulator,
            acc_ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));

        let fire_count = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let fc = fire_count.clone();

        let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let fc = fc.clone();
            Box::pin(async move {
                fc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                linear_chain_compiled(&cache).await
            })
        });

        let reactor = ReactorRuntime::new(
            graph_fn.clone(),
            ReactionMode::WhenAny,
            InputStrategy::Latest,
            boundary_rx,
            manual_rx,
            shutdown_rx,
        )
        .with_graph_name("recovery_test".to_string())
        .with_dal(dal.clone());

        let _reactor_handle = tokio::spawn(reactor.run());

        // Push event → accumulator → reactor → graph fires → cache persisted
        socket_tx
            .send(serde_json::to_vec(&AlphaData { value: 7.0 }).unwrap())
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(
            fire_count.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "graph should have fired once"
        );

        // Shut down cleanly (triggers final persist)
        shutdown_tx.send(true).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Verify cache was persisted in DAL
        let persisted = dal
            .checkpoint()
            .load_reactor_state("recovery_test")
            .await
            .unwrap();
        assert!(
            persisted.is_some(),
            "reactor state should be persisted in DAL"
        );

        // --- Second run: new reactor, same DAL → cache should be restored ---
        let (_boundary_tx2, boundary_rx2) = tokio::sync::mpsc::channel(10);
        let (_manual_tx2, manual_rx2) = tokio::sync::mpsc::channel(10);
        let (shutdown_tx2, shutdown_rx2) = shutdown_signal();

        let fire_count2 = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let fc2 = fire_count2.clone();
        let captured_cache: Arc<tokio::sync::Mutex<Option<InputCache>>> =
            Arc::new(tokio::sync::Mutex::new(None));
        let cc = captured_cache.clone();

        let graph_fn2: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let fc2 = fc2.clone();
            let cc = cc.clone();
            Box::pin(async move {
                fc2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                *cc.lock().await = Some(cache.clone());
                linear_chain_compiled(&cache).await
            })
        });

        let reactor2 = ReactorRuntime::new(
            graph_fn2,
            ReactionMode::WhenAny,
            InputStrategy::Latest,
            boundary_rx2,
            manual_rx2,
            shutdown_rx2,
        )
        .with_graph_name("recovery_test".to_string())
        .with_dal(dal.clone());

        let _reactor_handle2 = tokio::spawn(reactor2.run());

        // Give it a moment to load cache from DAL
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Force-fire to verify the restored cache has data
        _manual_tx2
            .send(cloacina::reactor::runtime::ManualCommand::ForceFire)
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        assert_eq!(
            fire_count2.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "graph should fire with restored cache"
        );

        // Verify the cache had the alpha source from the first run
        let snapshot = captured_cache.lock().await;
        assert!(
            snapshot.as_ref().unwrap().has("alpha"),
            "restored cache should contain 'alpha' from first run"
        );

        shutdown_tx2.send(true).unwrap();
    }

    /// Test: Health state machine transitions — Starting → Warming → Live.
    ///
    /// Creates a reactor with accumulator health channels, verifies it starts in
    /// Starting, transitions to Warming while waiting for accumulators, then to
    /// Live when all accumulators report healthy.
    #[tokio::test]
    async fn test_reactor_health_warming_to_live() {
        let (_boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(10);
        let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let graph_fn: CompiledGraphFn = Arc::new(|_cache: InputCache| {
            Box::pin(async { cloacina::computation_graph::types::GraphResult::completed(vec![]) })
        });

        let (reactor_health_tx, reactor_health_rx) = reactor_health_channel();

        // Create accumulator health channels (simulating 2 accumulators)
        let (alpha_health_tx, alpha_health_rx) = health_channel();
        let (beta_health_tx, beta_health_rx) = health_channel();

        let reactor = ReactorRuntime::new(
            graph_fn,
            ReactionMode::WhenAny,
            InputStrategy::Latest,
            boundary_rx,
            manual_rx,
            shutdown_rx,
        )
        .with_health(reactor_health_tx)
        .with_accumulator_health(vec![
            ("alpha".to_string(), alpha_health_rx),
            ("beta".to_string(), beta_health_rx),
        ]);

        // Reactor starts — should report Starting then Warming
        let _reactor_handle = tokio::spawn(reactor.run());

        // Give it a moment to enter the gating loop
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Should be Warming (both accumulators are still in Starting state)
        let health = reactor_health_rx.borrow().clone();
        assert!(
            matches!(health, ReactorHealth::Warming { .. }),
            "reactor should be Warming, got {:?}",
            health
        );

        // Alpha goes Live
        alpha_health_tx.send(AccumulatorHealth::Live).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Should still be Warming (beta not yet healthy)
        let health = reactor_health_rx.borrow().clone();
        assert!(
            matches!(health, ReactorHealth::Warming { .. }),
            "reactor should still be Warming with only alpha live, got {:?}",
            health
        );

        // Beta goes SocketOnly (passthrough — healthy by definition)
        beta_health_tx.send(AccumulatorHealth::SocketOnly).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Now both healthy ��� should be Live
        let health = reactor_health_rx.borrow().clone();
        assert_eq!(
            health,
            ReactorHealth::Live,
            "reactor should be Live when all accumulators healthy"
        );

        shutdown_tx.send(true).unwrap();
    }

    /// Test: Boundary sequence continuity across restart.
    ///
    /// Pushes events through an accumulator with DAL → verifies boundary+sequence
    /// persisted → creates new BoundarySender with restored sequence → verifies
    /// continuity (no gap).
    #[tokio::test]
    async fn test_boundary_sequence_continuity_across_restart() {
        let dal = test_dal().await;

        // --- First run: push 5 events, persist boundaries with sequence ---
        let (boundary_tx, mut boundary_rx) = tokio::sync::mpsc::channel(32);
        let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(32);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let checkpoint =
            CheckpointHandle::new(dal.clone(), "seq_test".to_string(), "alpha".to_string());

        let sender = BoundarySender::new(boundary_tx, SourceName::new("alpha"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "alpha".to_string(),
            shutdown: shutdown_rx.clone(),
            checkpoint: Some(checkpoint),
            health: None,
        };

        let _acc_handle = tokio::spawn(accumulator_runtime(
            TestPassthroughAccumulator,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));

        // Push 5 events
        for i in 1..=5 {
            socket_tx
                .send(serde_json::to_vec(&AlphaData { value: i as f64 }).unwrap())
                .await
                .unwrap();
        }

        // Drain receiver to let processing complete
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let mut received = 0;
        while boundary_rx.try_recv().is_ok() {
            received += 1;
        }
        assert_eq!(received, 5, "should receive all 5 boundaries");

        // Shut down
        shutdown_tx.send(true).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Check persisted boundary has sequence number
        let persisted = dal
            .checkpoint()
            .load_boundary("seq_test", "alpha")
            .await
            .unwrap();
        assert!(persisted.is_some(), "boundary should be persisted");
        let (_, seq) = persisted.unwrap();
        assert_eq!(seq, 5, "persisted sequence should be 5 after 5 events");

        // --- Second run: create new sender starting from persisted sequence ---
        let (boundary_tx2, mut boundary_rx2) = tokio::sync::mpsc::channel(32);
        let sender2 =
            BoundarySender::with_sequence(boundary_tx2, SourceName::new("alpha"), seq as u64);

        assert_eq!(
            sender2.sequence_number(),
            5,
            "restored sender should start at 5"
        );

        // Send one more event
        sender2.send(&AlphaData { value: 99.0 }).await.unwrap();
        assert_eq!(
            sender2.sequence_number(),
            6,
            "after one more send, sequence should be 6"
        );

        let _ = boundary_rx2.recv().await;
    }

    /// Test: State accumulator persists VecDeque to DAL and restores on restart.
    ///
    /// Writes values to a state accumulator → verifies persisted in DAL → restarts
    /// runtime with same DAL → verifies VecDeque loaded and initial boundary emitted.
    #[tokio::test]
    async fn test_state_accumulator_survives_restart() {
        use cloacina::accumulator::{StateAccumulator, state_accumulator_runtime};

        let dal = test_dal().await;

        // --- First run: push 3 values into state accumulator ---
        let (boundary_tx, mut boundary_rx) = tokio::sync::mpsc::channel(32);
        let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(32);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let checkpoint = CheckpointHandle::new(
            dal.clone(),
            "state_test".to_string(),
            "prev_outputs".to_string(),
        );

        let sender = BoundarySender::new(boundary_tx, SourceName::new("prev_outputs"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "prev_outputs".to_string(),
            shutdown: shutdown_rx,
            checkpoint: Some(checkpoint),
            health: None,
        };

        let acc = StateAccumulator::<AlphaData>::new(10); // capacity 10

        let _handle = tokio::spawn(state_accumulator_runtime(acc, ctx, socket_rx));

        // Push 3 values
        for v in [1.0, 2.0, 3.0] {
            socket_tx
                .send(serde_json::to_vec(&AlphaData { value: v }).unwrap())
                .await
                .unwrap();
        }

        // Poll boundaries until the accumulator has processed all 3 writes and
        // emitted the full list (each write emits the full list). Waits up to 5s
        // rather than a fixed sleep + non-blocking drain, which flakes when
        // processing lags under a loaded single-threaded test run.
        let mut last_boundary: Option<Vec<AlphaData>> = None;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(std::time::Duration::from_millis(200), boundary_rx.recv())
                .await
            {
                Ok(Some((_, bytes))) => {
                    // The boundary is a JSON-encoded window (`state_window_frame`
                    // uses `serde_json`) wrapped by `BoundarySender::send` via
                    // `types::serialize` — decode both layers: envelope → JSON → list.
                    if let Ok(list) = decode_state_window::<AlphaData>(&bytes) {
                        let complete = list.len() == 3;
                        last_boundary = Some(list);
                        if complete {
                            break;
                        }
                    }
                }
                Ok(None) => break, // channel closed
                Err(_) => {}       // recv timed out this round; keep waiting
            }
        }

        // Last boundary should be the full list [1.0, 2.0, 3.0]
        let list = last_boundary.expect("should have received boundary");
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].value, 1.0);
        assert_eq!(list[1].value, 2.0);
        assert_eq!(list[2].value, 3.0);

        // Shut down
        shutdown_tx.send(true).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Verify persisted in DAL
        let persisted = dal
            .checkpoint()
            .load_state_buffer("state_test", "prev_outputs")
            .await
            .unwrap();
        assert!(persisted.is_some(), "state buffer should be persisted");

        // --- Second run: new state accumulator, same DAL → should restore ---
        let (boundary_tx2, mut boundary_rx2) = tokio::sync::mpsc::channel(32);
        let (_socket_tx2, socket_rx2) = tokio::sync::mpsc::channel(32);
        let (shutdown_tx2, shutdown_rx2) = shutdown_signal();

        let checkpoint2 = CheckpointHandle::new(
            dal.clone(),
            "state_test".to_string(),
            "prev_outputs".to_string(),
        );

        let sender2 = BoundarySender::new(boundary_tx2, SourceName::new("prev_outputs"));
        let ctx2 = AccumulatorContext {
            output: sender2,
            name: "prev_outputs".to_string(),
            shutdown: shutdown_rx2,
            checkpoint: Some(checkpoint2),
            health: None,
        };

        let acc2 = StateAccumulator::<AlphaData>::new(10);
        let _handle2 = tokio::spawn(state_accumulator_runtime(acc2, ctx2, socket_rx2));

        // On startup, state_accumulator_runtime loads from DAL and emits the
        // restored list. Wait for it (up to 5s) rather than a fixed sleep +
        // single non-blocking try_recv, which flakes when the restore/emit lags.
        let restored = {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut received: Option<Vec<AlphaData>> = None;
            while tokio::time::Instant::now() < deadline {
                match tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    boundary_rx2.recv(),
                )
                .await
                {
                    Ok(Some((_, b))) => {
                        if let Ok(list) = decode_state_window::<AlphaData>(&b) {
                            received = Some(list);
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {}
                }
            }
            received.expect("should receive initial boundary from restored state")
        };

        assert_eq!(restored.len(), 3, "restored list should have 3 items");
        assert_eq!(restored[0].value, 1.0);
        assert_eq!(restored[1].value, 2.0);
        assert_eq!(restored[2].value, 3.0);

        shutdown_tx2.send(true).unwrap();
    }

    /// Test: Batch buffer survives crash via checkpoint.
    ///
    /// Buffers events in a batch accumulator → drops the runtime without flushing
    /// (simulating crash) → restarts with same DAL → verifies buffered events
    /// are restored from checkpoint.
    #[tokio::test]
    async fn test_batch_buffer_crash_recovery() {
        let dal = test_dal().await;

        // --- First run: buffer events, then "crash" (drop without flush) ---
        let (boundary_tx, _boundary_rx) = tokio::sync::mpsc::channel(32);
        let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(32);
        let (_shutdown_tx, shutdown_rx) = shutdown_signal(); // never send shutdown = simulate crash

        let checkpoint = CheckpointHandle::new(
            dal.clone(),
            "batch_crash_test".to_string(),
            "batcher".to_string(),
        );

        let sender = BoundarySender::new(boundary_tx, SourceName::new("batcher"));
        let ctx = AccumulatorContext {
            output: sender,
            name: "batcher".to_string(),
            shutdown: shutdown_rx,
            checkpoint: Some(checkpoint),
            health: None,
        };

        struct SumBatcher;
        #[async_trait::async_trait]
        impl cloacina::accumulator::BatchAccumulator for SumBatcher {
            type Output = AlphaData;
            fn process_batch(&mut self, events: Vec<Vec<u8>>) -> Option<AlphaData> {
                let parsed: Vec<AlphaData> = events
                    .iter()
                    .filter_map(|raw| serde_json::from_slice(raw).ok())
                    .collect();
                let sum: f64 = parsed.iter().map(|e| e.value).sum();
                Some(AlphaData { value: sum })
            }
        }

        let (_flush_tx, flush_rx) = cloacina::accumulator::flush_signal();
        let config = cloacina::accumulator::BatchAccumulatorConfig::default();

        let handle = tokio::spawn(cloacina::accumulator::batch_accumulator_runtime(
            SumBatcher, ctx, socket_rx, flush_rx, config,
        ));

        // Push 4 events — they buffer without flushing
        for v in [10.0, 20.0, 30.0, 40.0] {
            socket_tx
                .send(serde_json::to_vec(&AlphaData { value: v }).unwrap())
                .await
                .unwrap();
        }

        // Wait for events to be buffered and checkpointed
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        // "Crash" — abort the task without sending shutdown (no flush)
        handle.abort();
        let _ = handle.await; // wait for abort to complete

        // Verify the buffer was checkpointed in DAL
        let cp = dal
            .checkpoint()
            .load_checkpoint("batch_crash_test", "batcher")
            .await
            .unwrap();
        assert!(
            cp.is_some(),
            "batch buffer should be checkpointed even without flush"
        );

        // --- Second run: new batch accumulator, same DAL → buffer should restore ---
        let (boundary_tx2, mut boundary_rx2) = tokio::sync::mpsc::channel(32);
        let (_socket_tx2, socket_rx2) = tokio::sync::mpsc::channel(32);
        let (shutdown_tx2, shutdown_rx2) = shutdown_signal();

        let checkpoint2 = CheckpointHandle::new(
            dal.clone(),
            "batch_crash_test".to_string(),
            "batcher".to_string(),
        );

        let sender2 = BoundarySender::new(boundary_tx2, SourceName::new("batcher"));
        let ctx2 = AccumulatorContext {
            output: sender2,
            name: "batcher".to_string(),
            shutdown: shutdown_rx2,
            checkpoint: Some(checkpoint2),
            health: None,
        };

        let (flush_tx2, flush_rx2) = cloacina::accumulator::flush_signal();
        let config2 = cloacina::accumulator::BatchAccumulatorConfig::default();

        let _handle2 = tokio::spawn(cloacina::accumulator::batch_accumulator_runtime(
            SumBatcher, ctx2, socket_rx2, flush_rx2, config2,
        ));

        // Wait for restore
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Flush the restored buffer
        flush_tx2.send(()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Should get a boundary with the sum of the 4 restored events
        let (_, bytes) = boundary_rx2
            .try_recv()
            .expect("should receive boundary from restored+flushed buffer");
        let result: AlphaData = cloacina::computation_graph::types::deserialize(&bytes).unwrap();
        assert_eq!(
            result.value, 100.0,
            "restored batch should sum to 100 (10+20+30+40)"
        );

        shutdown_tx2.send(true).unwrap();
    }

    /// Test: Supervisor restarts crashed accumulator individually.
    ///
    /// Uses the ComputationGraphScheduler with an accumulator factory that produces
    /// an accumulator which panics after N events. Verifies the supervisor
    /// detects the crash and respawns the accumulator.
    #[tokio::test]
    async fn test_supervisor_individual_accumulator_restart() {
        use std::sync::atomic::{AtomicU32, Ordering};

        let registry = EndpointRegistry::new();
        let scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));

        let fire_count = Arc::new(AtomicU32::new(0));
        let fc = fire_count.clone();

        let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
            let fc = fc.clone();
            Box::pin(async move {
                fc.fetch_add(1, Ordering::SeqCst);
                cloacina::computation_graph::types::GraphResult::completed(vec![])
            })
        });

        /// Factory that produces accumulators that panic after 2 events on first spawn,
        /// then work normally on subsequent spawns.
        struct PanicAfterTwoFactory {
            spawn_count: std::sync::atomic::AtomicU32,
        }

        impl AccumulatorFactory for PanicAfterTwoFactory {
            fn spawn(
                &self,
                name: String,
                boundary_tx: tokio_mpsc::Sender<(SourceName, Vec<u8>)>,
                shutdown_rx: tokio::sync::watch::Receiver<bool>,
                config: AccumulatorSpawnConfig,
            ) -> (tokio_mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
                let (socket_tx, socket_rx) = tokio_mpsc::channel(64);
                let spawn_num = self
                    .spawn_count
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

                struct MaybePanicAccumulator {
                    count: u32,
                    should_panic: bool,
                }

                #[async_trait::async_trait]
                impl cloacina::accumulator::Accumulator for MaybePanicAccumulator {
                    type Output = AlphaData;
                    fn process(&mut self, event: Vec<u8>) -> Option<AlphaData> {
                        self.count += 1;
                        if self.should_panic && self.count >= 2 {
                            panic!("intentional test panic after 2 events");
                        }
                        serde_json::from_slice(&event).ok()
                    }
                }

                let sender = BoundarySender::new(boundary_tx, SourceName::new(&name));
                let ctx = AccumulatorContext {
                    output: sender,
                    name: name.clone(),
                    shutdown: shutdown_rx,
                    checkpoint: None,
                    health: config.health_tx,
                };

                let handle = tokio::spawn(accumulator_runtime(
                    MaybePanicAccumulator {
                        count: 0,
                        should_panic: spawn_num == 0, // only panic on first spawn
                    },
                    ctx,
                    socket_rx,
                    AccumulatorRuntimeConfig::default(),
                ));

                (socket_tx, handle)
            }
        }

        let decl = ComputationGraphDeclaration {
            name: "restart_test".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(PanicAfterTwoFactory {
                    spawn_count: AtomicU32::new(0),
                }),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionMode::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: None,
            reactor_name: None,
            topology: None,
        };

        scheduler.load_graph(decl).await.unwrap();

        // Helper: poll a predicate until it's true, or panic on timeout. Used in
        // place of fixed `sleep` waits so this test stays deterministic under
        // CPU contention from parallel test execution (the original cause of
        // CLOACINA-T-0530's intermittent failures in `angreal cloacina integration`).
        async fn poll_until<F: FnMut() -> bool>(
            mut pred: F,
            timeout: std::time::Duration,
            label: &str,
        ) {
            let deadline = std::time::Instant::now() + timeout;
            while std::time::Instant::now() < deadline {
                if pred() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("timed out waiting for: {}", label);
        }

        // Push event 1 and wait for the reactor to fire it. The reactor has a
        // ~100ms warming gate before going Live; under load this can be longer,
        // so poll instead of using a fixed sleep.
        let event = AlphaData { value: 1.0 };
        registry
            .send_to_accumulator_waiting(
                "alpha",
                EndpointScope::untenanted(),
                serde_json::to_vec(&event).unwrap(),
            )
            .await
            .unwrap();

        poll_until(
            || fire_count.load(Ordering::SeqCst) >= 1,
            std::time::Duration::from_secs(5),
            "first event to fire reactor",
        )
        .await;
        let fires_before = fire_count.load(Ordering::SeqCst);

        // Push event 2 — accumulator will panic on the 2nd process()
        registry
            .send_to_accumulator_waiting(
                "alpha",
                EndpointScope::untenanted(),
                serde_json::to_vec(&AlphaData { value: 2.0 }).unwrap(),
            )
            .await
            .unwrap();

        // Trigger supervisor check — poll because the panic propagation through
        // the spawned task is async and `is_finished()` may not be true the
        // instant after `send_to_accumulator_waiting` returns.
        let mut restarted = 0;
        let restart_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < restart_deadline {
            restarted = scheduler.check_and_restart_failed().await;
            if restarted >= 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            restarted, 1,
            "supervisor should detect and restart 1 accumulator"
        );

        // Push event 3 — the respawned accumulator (spawn_num=1) won't panic.
        // Poll for the next fire instead of relying on a fixed sleep.
        registry
            .send_to_accumulator_waiting(
                "alpha",
                EndpointScope::untenanted(),
                serde_json::to_vec(&AlphaData { value: 3.0 }).unwrap(),
            )
            .await
            .unwrap();

        poll_until(
            || fire_count.load(Ordering::SeqCst) > fires_before,
            std::time::Duration::from_secs(5),
            "graph to fire after accumulator restart",
        )
        .await;

        scheduler.shutdown_all().await;
    }

    /// CLOACINA-T-0915 finding 3: the supervisor must NOT hold the reactors
    /// write lock across its restart-backoff sleeps — list/health reads have
    /// to stay responsive while a restart is pending.
    ///
    /// Loads a graph whose graph_fn panics on every fire (killing the reactor
    /// task), drives one supervised restart (1s backoff), crashes it again so
    /// the next backoff is 2s, then — while `check_and_restart_failed` is
    /// mid-backoff — asserts `list_graphs()` completes well under the backoff
    /// duration. Before the fix, the read blocked behind the sleeping write
    /// lock and this timeout fired.
    #[tokio::test]
    async fn test_health_reads_responsive_during_restart_backoff() {
        use std::sync::atomic::{AtomicU32, Ordering};

        let registry = EndpointRegistry::new();
        let scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));

        /// Plain passthrough factory — the crash lives in the graph_fn, not
        /// the accumulator.
        struct PassthroughFactory;

        impl AccumulatorFactory for PassthroughFactory {
            fn spawn(
                &self,
                name: String,
                boundary_tx: tokio_mpsc::Sender<(SourceName, Vec<u8>)>,
                shutdown_rx: tokio::sync::watch::Receiver<bool>,
                config: AccumulatorSpawnConfig,
            ) -> (tokio_mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
                let (socket_tx, socket_rx) = tokio_mpsc::channel(64);
                let sender = BoundarySender::new(boundary_tx, SourceName::new(&name));
                let ctx = AccumulatorContext {
                    output: sender,
                    name: name.clone(),
                    shutdown: shutdown_rx,
                    checkpoint: None,
                    health: config.health_tx,
                };
                let handle = tokio::spawn(accumulator_runtime(
                    TestPassthroughAccumulator,
                    ctx,
                    socket_rx,
                    AccumulatorRuntimeConfig::default(),
                ));
                (socket_tx, handle)
            }
        }

        // A graph_fn that panics on every fire. The panic unwinds through the
        // in-process executor and the reactor's executor loop, killing the
        // reactor task — is_finished() goes true and the supervisor sees a
        // reactor crash.
        let fires = Arc::new(AtomicU32::new(0));
        let f = fires.clone();
        let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
            let f = f.clone();
            Box::pin(async move {
                let n = f.fetch_add(1, Ordering::SeqCst);
                if n < u32::MAX {
                    panic!("intentional reactor-killing panic (T-0915 backoff test)");
                }
                GraphResult::completed(vec![])
            })
        });

        let decl = ComputationGraphDeclaration {
            name: "t0915_backoff_graph".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: "t0915_alpha".to_string(),
                factory: Arc::new(PassthroughFactory),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionMode::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: None,
            reactor_name: None,
            topology: None,
        };
        scheduler.load_graph(decl).await.unwrap();

        async fn crash_reactor(registry: &EndpointRegistry, scheduler: &ComputationGraphScheduler) {
            registry
                .send_to_accumulator_waiting(
                    "t0915_alpha",
                    EndpointScope::untenanted(),
                    serde_json::to_vec(&AlphaData { value: 1.0 }).unwrap(),
                )
                .await
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let down = scheduler
                    .list_graphs()
                    .await
                    .iter()
                    .any(|g| g.name == "t0915_backoff_graph" && !g.running);
                if down {
                    return;
                }
                if std::time::Instant::now() > deadline {
                    panic!("timed out waiting for the reactor task to crash");
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }

        // Crash 1 → supervised restart (failure count 1, 1s backoff runs
        // inside this call).
        crash_reactor(&registry, &scheduler).await;
        let mut restarted = 0;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            restarted = scheduler.check_and_restart_failed().await;
            if restarted >= 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(restarted, 1, "first supervised reactor restart");

        // Crash 2 → next restart backs off for 2s (failure count 2).
        crash_reactor(&registry, &scheduler).await;
        let sup_sched = scheduler.clone();
        let supervisor = tokio::spawn(async move { sup_sched.check_and_restart_failed().await });

        // Let the supervisor take the lock, plan the restart, release the
        // lock, and enter its 2s backoff sleep.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        // The health surface must answer while the backoff is pending.
        let statuses = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            scheduler.list_graphs(),
        )
        .await
        .expect("list_graphs must not block behind the supervisor's restart backoff (T-0915)");
        assert!(
            statuses.iter().any(|g| g.name == "t0915_backoff_graph"),
            "graph should still be listed while its restart is pending"
        );

        // The pass itself still completes and restarts the reactor.
        let restarted = tokio::time::timeout(std::time::Duration::from_secs(10), supervisor)
            .await
            .expect("supervisor pass should finish after the backoff")
            .unwrap();
        assert_eq!(
            restarted, 1,
            "supervisor should restart the crashed reactor after the unlocked backoff"
        );

        scheduler.shutdown_all().await;
    }

    /// CLOACINA-T-0915 finding 2: a sequential queue persisted before a crash
    /// mid-drain must come back on a fresh `ReactorRuntime::run` and drain ahead of
    /// new boundaries, in order.
    #[tokio::test]
    async fn test_reactor_restart_restores_sequential_queue() {
        let dal = test_dal().await;
        let graph = "t0915_seq_restore";

        // Persist reactor state the way a crash mid-drain leaves it: two
        // queued boundaries that were never applied to the cache.
        let cache_entries: std::collections::HashMap<SourceName, Vec<u8>> = Default::default();
        let dirty: std::collections::HashMap<SourceName, bool> = Default::default();
        let queued: std::collections::VecDeque<(SourceName, Vec<u8>)> = vec![
            (
                SourceName::new("alpha"),
                serialize(&AlphaData { value: 1.0 }).unwrap(),
            ),
            (
                SourceName::new("alpha"),
                serialize(&AlphaData { value: 2.0 }).unwrap(),
            ),
        ]
        .into();
        dal.checkpoint()
            .save_reactor_state(
                graph,
                serde_json::to_vec(&cache_entries).unwrap(),
                serde_json::to_vec(&dirty).unwrap(),
                Some(serde_json::to_vec(&queued).unwrap()),
            )
            .await
            .unwrap();

        // Fresh reactor over the same DAL: the restored queue must seed the
        // sequential executor.
        let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(10);
        let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let seen: Arc<tokio::sync::Mutex<Vec<f64>>> = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let seen_inner = seen.clone();
        let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let seen = seen_inner.clone();
            Box::pin(async move {
                if let Some(Ok(alpha)) = cache.get::<AlphaData>("alpha") {
                    seen.lock().await.push(alpha.value);
                }
                GraphResult::completed(vec![])
            })
        });

        let reactor = ReactorRuntime::new(
            graph_fn,
            ReactionMode::WhenAny,
            InputStrategy::Sequential,
            boundary_rx,
            manual_rx,
            shutdown_rx,
        )
        .with_graph_name(graph.to_string())
        .with_dal(dal.clone());
        let reactor_handle = tokio::spawn(reactor.run());

        // A sequential drain runs on the next strategy signal; send one live
        // boundary so the restored items (1.0, 2.0) drain ahead of it.
        boundary_tx
            .send((
                SourceName::new("alpha"),
                serialize(&AlphaData { value: 3.0 }).unwrap(),
            ))
            .await
            .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while seen.lock().await.len() < 3 && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            *seen.lock().await,
            vec![1.0, 2.0, 3.0],
            "restored queue items must drain first, in order, before the live boundary"
        );

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), reactor_handle).await;
    }

    /// CLOACINA-T-0915 finding 2 (dirty flags): persisted dirty flags must
    /// overlay the expected-source seed on a fresh `ReactorRuntime::run`, so a
    /// WhenAll graph that had seen `alpha` before the crash fires when only
    /// `beta` arrives in the new life. A stale flag for a source that is no
    /// longer expected must be dropped (it would otherwise wedge `all_set()`
    /// forever).
    #[tokio::test]
    async fn test_reactor_restart_restores_dirty_flags() {
        let dal = test_dal().await;
        let graph = "t0915_dirty_restore";

        // Persisted state from the previous life: alpha had arrived (cache
        // entry + dirty flag) while WhenAll still waited on beta. The unset
        // "gone" flag simulates a de-scoped source and must NOT be overlaid.
        let mut cache_entries: std::collections::HashMap<SourceName, Vec<u8>> = Default::default();
        cache_entries.insert(
            SourceName::new("alpha"),
            serialize(&AlphaData { value: 4.0 }).unwrap(),
        );
        let mut dirty: std::collections::HashMap<SourceName, bool> = Default::default();
        dirty.insert(SourceName::new("alpha"), true);
        dirty.insert(SourceName::new("gone"), false);
        dal.checkpoint()
            .save_reactor_state(
                graph,
                serde_json::to_vec(&cache_entries).unwrap(),
                serde_json::to_vec(&dirty).unwrap(),
                None,
            )
            .await
            .unwrap();

        let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(10);
        let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();

        let fires = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let fires_inner = fires.clone();
        let captured: Arc<tokio::sync::Mutex<Option<InputCache>>> =
            Arc::new(tokio::sync::Mutex::new(None));
        let captured_inner = captured.clone();
        let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let fires = fires_inner.clone();
            let captured = captured_inner.clone();
            Box::pin(async move {
                fires.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                *captured.lock().await = Some(cache.clone());
                GraphResult::completed(vec![])
            })
        });

        let reactor = ReactorRuntime::new(
            graph_fn,
            ReactionMode::WhenAll,
            InputStrategy::Latest,
            boundary_rx,
            manual_rx,
            shutdown_rx,
        )
        .with_graph_name(graph.to_string())
        .with_expected_sources(vec![SourceName::new("alpha"), SourceName::new("beta")])
        .with_dal(dal.clone());
        let reactor_handle = tokio::spawn(reactor.run());

        // Only beta arrives in this life. WhenAll can fire ONLY because
        // alpha's dirty flag was restored from the checkpoint.
        boundary_tx
            .send((
                SourceName::new("beta"),
                serialize(&AlphaData { value: 5.0 }).unwrap(),
            ))
            .await
            .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while fires.load(std::sync::atomic::Ordering::SeqCst) < 1
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            fires.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "WhenAll should fire on beta alone because alpha's dirty flag was restored"
        );

        let snapshot = captured.lock().await;
        let cache = snapshot.as_ref().expect("fire should capture the cache");
        assert_eq!(
            cache.get::<AlphaData>("alpha").unwrap().unwrap().value,
            4.0,
            "restored cache should carry alpha from the previous life"
        );
        assert!(cache.has("beta"), "live beta boundary should be cached");

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), reactor_handle).await;
    }
} // mod resilience_tests

// =============================================================================
// Split-form and trigger-less macros (CLOACINA-T-0538)
// =============================================================================
//
// These exercise the `#[reactor]` macro and the new `trigger = reactor(T)` /
// no-trigger forms of `#[computation_graph]`. End-to-end scheduler wiring
// for the split form is covered elsewhere (M5); these tests verify that the
// macros expand, type-bind at compile time, and land in the expected
// Runtime registries via inventory.

#[cloacina_macros::reactor(
    name = "cloaci_t_0538_reactor_split",
    accumulators = [alpha],
    criteria = when_any(alpha),
)]
pub struct CloaciT0538SplitReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("cloaci_t_0538_reactor_split"),
    graph = {
        entry(alpha) -> output,
    }
)]
pub mod cloaci_t_0538_split_graph {
    use super::*;

    pub async fn entry(alpha: Option<&AlphaData>) -> ProcessedData {
        ProcessedData {
            result: alpha.map(|a| a.value).unwrap_or(0.0) * 3.0,
        }
    }

    pub async fn output(input: &ProcessedData) -> OutputConfirmation {
        OutputConfirmation {
            published: true,
            value: input.result,
        }
    }
}

#[cloacina_macros::computation_graph(graph = {
    entry -> output,
})]
pub mod cloaci_t_0538_triggerless_graph {
    use super::*;
    use cloacina::Context;
    use serde_json::Value;

    /// Entry node receives the workflow context directly. Pulls the
    /// `alpha_value` key out and feeds the rest of the graph.
    pub async fn entry(ctx: &Context<Value>) -> ProcessedData {
        let value = ctx
            .get("alpha_value")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        ProcessedData {
            result: value + 1.0,
        }
    }

    pub async fn output(input: &ProcessedData) -> OutputConfirmation {
        OutputConfirmation {
            published: true,
            value: input.result,
        }
    }
}

#[tokio::test]
async fn test_cloaci_t_0538_reactor_trait_constants() {
    use cloacina::{ReactionMode, Reactor};
    assert_eq!(
        <CloaciT0538SplitReactor as Reactor>::NAME,
        "cloaci_t_0538_reactor_split"
    );
    assert_eq!(
        <CloaciT0538SplitReactor as Reactor>::ACCUMULATORS,
        &["alpha"]
    );
    assert_eq!(
        <CloaciT0538SplitReactor as Reactor>::REACTION_MODE,
        ReactionMode::WhenAny
    );
}

#[tokio::test]
async fn test_cloaci_t_0540_triggerless_graph_trait() {
    // CLOACINA-T-0540 M2.5: trigger-less graphs implement `TriggerlessGraph`,
    // exposing both the compiled fn and terminal node names through a single
    // type-path-addressable surface. Reactor-triggered graphs do NOT
    // implement this trait — that omission is the compile-time gate that
    // keeps `#[task(invokes = computation_graph(H))]` from binding to a
    // reactor-driven graph.
    use cloacina::{Context, TriggerlessGraph};
    use serde_json::Value;

    type Handle = __CGHandle_cloaci_t_0538_triggerless_graph;

    assert_eq!(Handle::terminal_node_names(), &["output"]);

    let graph_fn = Handle::compiled_fn();
    let mut ctx: Context<Value> = Context::new();
    ctx.insert("alpha_value", serde_json::json!(7.0)).unwrap();
    let result = graph_fn(ctx).await;

    match result {
        cloacina::computation_graph::GraphResult::Completed { outputs, .. } => {
            assert_eq!(outputs.len(), 1, "single terminal node");
            // Macro pre-serializes terminal outputs to Value for trigger-less.
            let v: &Value = outputs[0]
                .downcast_ref::<Value>()
                .expect("trigger-less terminal output should be a serde_json::Value");
            // entry: 7.0 + 1.0 = 8.0; output passes through as
            // OutputConfirmation { published: true, value: 8.0 }.
            assert_eq!(v["published"], true);
            assert_eq!(v["value"], 8.0);
        }
        other => panic!("expected Completed, got {:?}", other),
    }
}

#[tokio::test]
async fn test_cloaci_t_0540_graph_handle_consts() {
    // CLOACINA-T-0540 M1: every #[computation_graph] emits a __CGHandle_<mod> unit
    // struct that implements `Graph` with NAME + IS_TRIGGERLESS consts.
    use cloacina::Graph;
    assert_eq!(
        <__CGHandle_cloaci_t_0538_split_graph as Graph>::NAME,
        "cloaci_t_0538_split_graph"
    );
    // The IS_TRIGGERLESS asserts below check macro-emitted const values.
    // Clippy flags them as "constant assertion"; that's the point — these
    // are runtime sanity checks for what the macro should produce.
    #[allow(clippy::assertions_on_constants)]
    {
        assert!(!<__CGHandle_cloaci_t_0538_split_graph as Graph>::IS_TRIGGERLESS);
        assert_eq!(
            <__CGHandle_cloaci_t_0538_triggerless_graph as Graph>::NAME,
            "cloaci_t_0538_triggerless_graph"
        );
        assert!(<__CGHandle_cloaci_t_0538_triggerless_graph as Graph>::IS_TRIGGERLESS);
    }
}

#[tokio::test]
async fn test_cloaci_t_0538_split_form_compiled_fn_runs() {
    // Split-form graph: compiled fn is present and runs against an
    // InputCache identically to a bundled-form graph with the same
    // topology. This proves the macro expansion produced valid Rust
    // (including the compile-time subset-check const block referencing
    // `<CloaciT0538SplitReactor as Reactor>::ACCUMULATORS`).
    let mut cache = InputCache::new();
    cache.update(
        SourceName::new("alpha"),
        serialize(&AlphaData { value: 2.0 }).unwrap(),
    );
    let result = cloaci_t_0538_split_graph_compiled(&cache).await;
    assert!(result.is_completed(), "split-form graph should complete");
}

#[tokio::test]
async fn test_cloaci_t_0538_triggerless_form_compiled_fn_runs() {
    // Trigger-less compiled fn now takes a `&Context<Value>` and pulls inputs
    // out of it. The test seeds a context with the data the entry node
    // expects, then invokes the compiled fn directly.
    use cloacina::Context;
    use serde_json::Value;
    let mut ctx: Context<Value> = Context::new();
    ctx.insert("alpha_value", serde_json::json!(4.0)).unwrap();
    let result = cloaci_t_0538_triggerless_graph_compiled(&ctx).await;
    assert!(result.is_completed(), "trigger-less graph should complete");
}

#[tokio::test]
async fn test_cloaci_t_0538_split_form_scheduler_end_to_end() {
    // Exercise the new `ComputationGraphScheduler::load_graph_split` path
    // against a reactor registration (what `#[reactor]` emits) and a graph
    // compiled function (what the split-form `#[computation_graph]` emits).
    // Push an event through the accumulator registry and assert the graph
    // fires.
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphScheduler,
    };
    use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
    use cloacina::tenant_scope::TenantScope;
    use cloacina::{ReactionMode, ReactorRegistration};
    use cloacina_computation_graph::CompiledGraphFn;
    use std::sync::atomic::{AtomicU32, Ordering};

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let fire_count = Arc::new(AtomicU32::new(0));
    let fire_count_inner = fire_count.clone();
    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = fire_count_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            cloaci_t_0538_split_graph_compiled(&cache).await
        })
    });

    let reactor_reg = ReactorRegistration {
        name: "cloaci_t_0538_reactor_split".to_string(),
        accumulator_names: vec!["alpha".to_string()],
        accumulator_specs: vec![],
        reaction_mode: ReactionMode::WhenAny,
        criteria_accumulators: vec![],
        constructor: None,
    };

    scheduler
        .load_graph_split(
            "cloaci_t_0538_split_scheduler".to_string(),
            graph_fn,
            &reactor_reg,
            vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(TestAccumulatorFactory),
            }],
            None,
        )
        .await
        .expect("load_graph_split should succeed");

    registry
        .send_to_accumulator_waiting(
            "alpha",
            EndpointScope::untenanted(),
            serde_json::to_vec(&AlphaData { value: 7.0 }).unwrap(),
        )
        .await
        .unwrap();

    // Poll for the fire rather than a fixed sleep.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && fire_count.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        fire_count.load(Ordering::SeqCst),
        1,
        "split-form graph should have fired via the reactor"
    );

    scheduler
        .unload_graph("cloaci_t_0538_split_scheduler", TenantScope::untenanted())
        .await
        .expect("unload should succeed");
}

#[tokio::test]
async fn test_cloaci_t_0540_triggerless_runtime_registry() {
    // CLOACINA-T-0540 M2: trigger-less graphs are registered into the Runtime
    // `triggerless_graphs` registry (Context-shaped fn), not into the
    // ComputationGraphScheduler (which only handles reactor-driven graphs).
    use cloacina::{Context, Runtime, TriggerlessGraphRegistration};
    use serde_json::Value;

    let rt = Runtime::empty();
    rt.register_triggerless_graph("cloaci_t_0540_demo".to_string(), || {
        TriggerlessGraphRegistration {
            name: "cloaci_t_0540_demo".to_string(),
            graph_fn: std::sync::Arc::new(|ctx: Context<Value>| {
                Box::pin(async move { cloaci_t_0538_triggerless_graph_compiled(&ctx).await })
            }),
            terminal_node_names: vec!["output".to_string()],
        }
    });

    let names = rt.triggerless_graph_names();
    assert_eq!(names, vec!["cloaci_t_0540_demo".to_string()]);

    let reg = rt.get_triggerless_graph("cloaci_t_0540_demo").unwrap();
    assert_eq!(reg.terminal_node_names, vec!["output".to_string()]);

    let mut ctx: Context<Value> = Context::new();
    ctx.insert("alpha_value", serde_json::json!(11.0)).unwrap();
    let result = (reg.graph_fn)(ctx).await;
    assert!(result.is_completed());

    assert!(rt.unregister_triggerless_graph("cloaci_t_0540_demo"));
    assert!(rt.get_triggerless_graph("cloaci_t_0540_demo").is_none());
}

#[tokio::test]
async fn test_cloaci_t_0538_split_missing_accumulator_fails() {
    use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
    use cloacina::reactor::endpoints::EndpointRegistry;
    use cloacina::{ReactionMode, ReactorRegistration};
    use cloacina_computation_graph::CompiledGraphFn;

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry);

    let graph_fn: CompiledGraphFn =
        Arc::new(|_cache: InputCache| Box::pin(async { unreachable!() }));

    // Reactor declares `alpha` but we supply no accumulators.
    let reactor_reg = ReactorRegistration {
        name: "cloaci_t_0538_broken_reactor".to_string(),
        accumulator_names: vec!["alpha".to_string()],
        accumulator_specs: vec![],
        reaction_mode: ReactionMode::WhenAny,
        criteria_accumulators: vec![],
        constructor: None,
    };

    let result = scheduler
        .load_graph_split(
            "cloaci_t_0538_broken".to_string(),
            graph_fn,
            &reactor_reg,
            vec![],
            None,
        )
        .await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("accumulator 'alpha'"));
}

// =============================================================================
// CLOACINA-T-0544 M2: cross-graph fan-out via shared reactor (single scheduler API)
// =============================================================================

/// Two graphs declaring `trigger = reactor(R)` share a single reactor
/// instance: one event into R's accumulator fires both graphs. This is the
/// runtime fan-out promise locked in CLOACINA-T-0544 — same scheduler, two
/// `load_graph_split` calls naming the same reactor, both subscribers
/// receive the same firing.
#[tokio::test]
async fn test_cloaci_t_0544_two_graphs_share_one_reactor_via_split_form() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphScheduler,
    };
    use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
    use cloacina::tenant_scope::TenantScope;
    use cloacina::{ReactionMode, ReactorRegistration};
    use cloacina_computation_graph::CompiledGraphFn;
    use std::sync::atomic::{AtomicU32, Ordering};

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    // Two independent fire counters — one per subscribed graph.
    let g1_fires = Arc::new(AtomicU32::new(0));
    let g2_fires = Arc::new(AtomicU32::new(0));

    let g1_inner = g1_fires.clone();
    let g1_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = g1_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            cloaci_t_0538_split_graph_compiled(&cache).await
        })
    });
    let g2_inner = g2_fires.clone();
    let g2_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = g2_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            cloaci_t_0538_split_graph_compiled(&cache).await
        })
    });

    let reactor_reg = ReactorRegistration {
        name: "cloaci_t_0544_shared_reactor".to_string(),
        accumulator_names: vec!["alpha".to_string()],
        accumulator_specs: vec![],
        reaction_mode: ReactionMode::WhenAny,
        criteria_accumulators: vec![],
        constructor: None,
    };

    let accs = || {
        vec![AccumulatorDeclaration {
            name: "alpha".to_string(),
            factory: Arc::new(TestAccumulatorFactory),
        }]
    };

    scheduler
        .load_graph_split("g1".to_string(), g1_fn, &reactor_reg, accs(), None)
        .await
        .expect("g1 load");
    scheduler
        .load_graph_split("g2".to_string(), g2_fn, &reactor_reg, accs(), None)
        .await
        .expect("g2 binds to existing reactor");

    // One event into alpha — both subscribers should fire on the same firing.
    registry
        .send_to_accumulator_waiting(
            "alpha",
            EndpointScope::untenanted(),
            serde_json::to_vec(&AlphaData { value: 4.0 }).unwrap(),
        )
        .await
        .unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline
        && (g1_fires.load(Ordering::SeqCst) == 0 || g2_fires.load(Ordering::SeqCst) == 0)
    {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(g1_fires.load(Ordering::SeqCst), 1, "g1 should have fired");
    assert_eq!(g2_fires.load(Ordering::SeqCst), 1, "g2 should have fired");

    // list_graphs reports both bindings.
    let mut listed: Vec<String> = scheduler
        .list_graphs()
        .await
        .into_iter()
        .map(|s| s.name)
        .collect();
    listed.sort();
    assert_eq!(listed, vec!["g1".to_string(), "g2".to_string()]);

    // Unloading g1 leaves the reactor running for g2; another event still
    // fires g2.
    scheduler
        .unload_graph("g1", TenantScope::untenanted())
        .await
        .unwrap();
    registry
        .send_to_accumulator_waiting(
            "alpha",
            EndpointScope::untenanted(),
            serde_json::to_vec(&AlphaData { value: 5.0 }).unwrap(),
        )
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && g2_fires.load(Ordering::SeqCst) < 2 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        g1_fires.load(Ordering::SeqCst),
        1,
        "g1 should not fire after unbind"
    );
    assert_eq!(
        g2_fires.load(Ordering::SeqCst),
        2,
        "g2 should fire again after g1 unbinds"
    );

    // Unloading g2 (the last subscriber) tears down the reactor.
    scheduler
        .unload_graph("g2", TenantScope::untenanted())
        .await
        .unwrap();
    assert!(scheduler.list_graphs().await.is_empty());
}

/// A second graph naming the same reactor with a different contract is
/// rejected — silently binding would drop the second package's
/// accumulator/criteria expectations.
#[tokio::test]
async fn test_cloaci_t_0544_contract_mismatch_rejected() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphScheduler,
    };
    use cloacina::reactor::endpoints::EndpointRegistry;
    use cloacina::{ReactionMode, ReactorRegistration};
    use cloacina_computation_graph::CompiledGraphFn;

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry);

    let nop: CompiledGraphFn = Arc::new(|_cache: InputCache| {
        Box::pin(async { cloacina::computation_graph::GraphResult::completed(vec![]) })
    });

    let reactor_v1 = ReactorRegistration {
        name: "cloaci_t_0544_clash".to_string(),
        accumulator_names: vec!["alpha".to_string()],
        accumulator_specs: vec![],
        reaction_mode: ReactionMode::WhenAny,
        criteria_accumulators: vec![],
        constructor: None,
    };
    scheduler
        .load_graph_split(
            "first".to_string(),
            nop.clone(),
            &reactor_v1,
            vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(TestAccumulatorFactory),
            }],
            None,
        )
        .await
        .expect("first load");

    // Second declaration names the same reactor but with a different mode.
    let reactor_v2 = ReactorRegistration {
        name: "cloaci_t_0544_clash".to_string(),
        accumulator_names: vec!["alpha".to_string()],
        accumulator_specs: vec![],
        reaction_mode: ReactionMode::WhenAll,
        criteria_accumulators: vec![],
        constructor: None,
    };
    let err = scheduler
        .load_graph_split(
            "second".to_string(),
            nop,
            &reactor_v2,
            vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(TestAccumulatorFactory),
            }],
            None,
        )
        .await
        .expect_err("contract mismatch should reject");
    assert!(
        err.contains("reaction criteria differ"),
        "error should pinpoint the criteria mismatch: {err}"
    );

    scheduler
        .unload_graph("first", TenantScope::untenanted())
        .await
        .unwrap();
}

/// Dispatch is concurrent: a slow subscriber doesn't push out the fast one's
/// completion. With sequential dispatch, the fast subscriber would have to
/// wait for the slow one's `.await` to return before its own future was even
/// polled. With `join_all`, both run at once and the fast one finishes well
/// before the slow one.
#[tokio::test]
async fn test_cloaci_t_0544_dispatch_is_concurrent() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphScheduler,
    };
    use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
    use cloacina::tenant_scope::TenantScope;
    use cloacina::{ReactionMode, ReactorRegistration};
    use cloacina_computation_graph::CompiledGraphFn;
    use std::sync::atomic::{AtomicI64, Ordering};

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    // Capture each subscriber's completion timestamp (millis since the first
    // subscriber started). The slow one sleeps 200ms; the fast one finishes
    // immediately. Under concurrent dispatch the fast subscriber's
    // completion timestamp is well below 200ms; under sequential dispatch
    // it would be 200ms+ since join_all polls in order.
    let fast_completed_ms = Arc::new(AtomicI64::new(-1));
    let slow_completed_ms = Arc::new(AtomicI64::new(-1));
    let started = Arc::new(std::sync::Mutex::new(None::<std::time::Instant>));

    let started_fast = started.clone();
    let fast_done = fast_completed_ms.clone();
    let fast_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
        let started = started_fast.clone();
        let done = fast_done.clone();
        Box::pin(async move {
            {
                let mut g = started.lock().unwrap();
                if g.is_none() {
                    *g = Some(std::time::Instant::now());
                }
            }
            let start = started.lock().unwrap().unwrap();
            done.store(start.elapsed().as_millis() as i64, Ordering::SeqCst);
            cloacina::computation_graph::GraphResult::completed(vec![])
        })
    });

    let started_slow = started.clone();
    let slow_done = slow_completed_ms.clone();
    let slow_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
        let started = started_slow.clone();
        let done = slow_done.clone();
        Box::pin(async move {
            {
                let mut g = started.lock().unwrap();
                if g.is_none() {
                    *g = Some(std::time::Instant::now());
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            let start = started.lock().unwrap().unwrap();
            done.store(start.elapsed().as_millis() as i64, Ordering::SeqCst);
            cloacina::computation_graph::GraphResult::completed(vec![])
        })
    });

    let reactor_reg = ReactorRegistration {
        name: "cloaci_t_0544_concurrent_reactor".to_string(),
        accumulator_names: vec!["alpha".to_string()],
        accumulator_specs: vec![],
        reaction_mode: ReactionMode::WhenAny,
        criteria_accumulators: vec![],
        constructor: None,
    };
    let accs = || {
        vec![AccumulatorDeclaration {
            name: "alpha".to_string(),
            factory: Arc::new(TestAccumulatorFactory),
        }]
    };
    scheduler
        .load_graph_split("fast".to_string(), fast_fn, &reactor_reg, accs(), None)
        .await
        .unwrap();
    scheduler
        .load_graph_split("slow".to_string(), slow_fn, &reactor_reg, accs(), None)
        .await
        .unwrap();

    registry
        .send_to_accumulator_waiting(
            "alpha",
            EndpointScope::untenanted(),
            serde_json::to_vec(&AlphaData { value: 1.0 }).unwrap(),
        )
        .await
        .unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline
        && (fast_completed_ms.load(Ordering::SeqCst) < 0
            || slow_completed_ms.load(Ordering::SeqCst) < 0)
    {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let fast_ms = fast_completed_ms.load(Ordering::SeqCst);
    let slow_ms = slow_completed_ms.load(Ordering::SeqCst);
    assert!(
        fast_ms >= 0 && slow_ms >= 0,
        "both subscribers should complete (fast={fast_ms}ms, slow={slow_ms}ms)"
    );
    assert!(
        fast_ms < 100,
        "fast subscriber should not be blocked by slow subscriber (fast={fast_ms}ms, slow={slow_ms}ms)"
    );
    assert!(
        slow_ms >= 180,
        "slow subscriber should still take ~200ms (slow={slow_ms}ms)"
    );

    scheduler
        .unload_graph("fast", TenantScope::untenanted())
        .await
        .unwrap();
    scheduler
        .unload_graph("slow", TenantScope::untenanted())
        .await
        .unwrap();
}

/// CLOACINA-T-0545 M1: the new public `load_reactor` + `bind_graph_to_reactor` API
/// can spawn a reactor with no subscribers and then attach a graph to it.
/// Proves the explicit pair the reconciler will call (CLOACINA-T-0545 M2/M3) works
/// independently of `load_graph`.
#[tokio::test]
async fn test_cloaci_t_0545_load_reactor_then_bind_graph() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphScheduler,
    };
    use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
    use cloacina::tenant_scope::TenantScope;
    use cloacina_computation_graph::CompiledGraphFn;
    use std::sync::atomic::{AtomicU32, Ordering};

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    // Step 1: load the reactor with no subscribers.
    scheduler
        .load_reactor(
            "cloaci_t_0545_standalone_reactor".to_string(),
            vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(TestAccumulatorFactory),
            }],
            cloacina::reactor::runtime::ReactionMode::WhenAny,
            cloacina::reactor::runtime::InputStrategy::Latest,
            None,
            vec![],
            None,
        )
        .await
        .expect("load_reactor should spawn the reactor with empty subscribers");

    // The reactor is addressable in the registry under its own name (no
    // aliasing because we passed `register_aliases: vec![]`).
    assert!(
        registry
            .get_reactor_handle(
                "cloaci_t_0545_standalone_reactor",
                EndpointScope::untenanted()
            )
            .await
            .is_some(),
        "reactor should be in the endpoint registry under its name"
    );

    // No subscribers yet → list_graphs is empty.
    assert!(scheduler.list_graphs().await.is_empty());

    // Step 2: idempotent re-load with the same contract is a no-op.
    scheduler
        .load_reactor(
            "cloaci_t_0545_standalone_reactor".to_string(),
            vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(TestAccumulatorFactory),
            }],
            cloacina::reactor::runtime::ReactionMode::WhenAny,
            cloacina::reactor::runtime::InputStrategy::Latest,
            None,
            vec![],
            None,
        )
        .await
        .expect("idempotent load_reactor should succeed when contract matches");

    // Step 3: idempotent re-load with a different contract is rejected.
    let err = scheduler
        .load_reactor(
            "cloaci_t_0545_standalone_reactor".to_string(),
            vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(TestAccumulatorFactory),
            }],
            cloacina::reactor::runtime::ReactionMode::WhenAll,
            cloacina::reactor::runtime::InputStrategy::Latest,
            None,
            vec![],
            None,
        )
        .await
        .expect_err("contract mismatch should reject");
    assert!(
        err.contains("reaction criteria differ"),
        "error should pinpoint criteria mismatch: {err}"
    );

    // Step 4: bind a graph to the existing reactor.
    let fires = Arc::new(AtomicU32::new(0));
    let fires_inner = fires.clone();
    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = fires_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            cloaci_t_0538_split_graph_compiled(&cache).await
        })
    });
    scheduler
        .bind_graph_to_reactor(
            "g1".to_string(),
            "cloaci_t_0545_standalone_reactor".to_string(),
            TenantScope::untenanted(),
            graph_fn,
        )
        .await
        .expect("bind should succeed against the loaded reactor");

    // Push event → graph fires.
    registry
        .send_to_accumulator_waiting(
            "alpha",
            EndpointScope::untenanted(),
            serde_json::to_vec(&AlphaData { value: 1.0 }).unwrap(),
        )
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && fires.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(fires.load(Ordering::SeqCst), 1);

    // Step 5: bind_graph_to_reactor against an unloaded reactor errors.
    let dummy: CompiledGraphFn = Arc::new(|_cache: InputCache| {
        Box::pin(async { cloacina::computation_graph::GraphResult::completed(vec![]) })
    });
    let err = scheduler
        .bind_graph_to_reactor(
            "g2".to_string(),
            "no_such_reactor".to_string(),
            TenantScope::untenanted(),
            dummy,
        )
        .await
        .expect_err("bind to missing reactor should error");
    assert!(err.contains("not loaded"));

    // Cleanup via M4 primitives.
    scheduler
        .unbind_graph_from_reactor("g1", TenantScope::untenanted())
        .await
        .unwrap();
    scheduler
        .unload_reactor(
            "cloaci_t_0545_standalone_reactor",
            TenantScope::untenanted(),
        )
        .await
        .unwrap();
}

/// `unbind_graph_from_reactor` removes a subscriber but leaves the reactor
/// running, so a new subscriber can attach later and start receiving
/// firings from the same reactor instance.
#[tokio::test]
async fn test_cloaci_t_0544_unbind_keeps_reactor_running() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphScheduler,
    };
    use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
    use cloacina::tenant_scope::TenantScope;
    use cloacina::{ReactionMode, ReactorRegistration};
    use cloacina_computation_graph::CompiledGraphFn;
    use std::sync::atomic::{AtomicU32, Ordering};

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let g_fires = Arc::new(AtomicU32::new(0));
    let later_fires = Arc::new(AtomicU32::new(0));
    let g_inner = g_fires.clone();
    let g_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = g_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            cloaci_t_0538_split_graph_compiled(&cache).await
        })
    });
    let later_inner = later_fires.clone();
    let later_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = later_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            cloaci_t_0538_split_graph_compiled(&cache).await
        })
    });

    let reactor_reg = ReactorRegistration {
        name: "cloaci_t_0544_unbind_reactor".to_string(),
        accumulator_names: vec!["alpha".to_string()],
        accumulator_specs: vec![],
        reaction_mode: ReactionMode::WhenAny,
        criteria_accumulators: vec![],
        constructor: None,
    };
    let accs = || {
        vec![AccumulatorDeclaration {
            name: "alpha".to_string(),
            factory: Arc::new(TestAccumulatorFactory),
        }]
    };
    scheduler
        .load_graph_split("g".to_string(), g_fn, &reactor_reg, accs(), None)
        .await
        .unwrap();

    // Unbind: subscriber removed, reactor still alive.
    let reactor = scheduler
        .unbind_graph_from_reactor("g", TenantScope::untenanted())
        .await
        .unwrap();
    assert_eq!(reactor.name, "cloaci_t_0544_unbind_reactor");
    assert_eq!(reactor.tenant_id, None);
    assert!(scheduler.list_graphs().await.is_empty());

    // Attach a new subscriber to the same reactor — should bind to the
    // already-running instance via the M2 idempotent path.
    scheduler
        .load_graph_split("later".to_string(), later_fn, &reactor_reg, accs(), None)
        .await
        .unwrap();

    // Push an event; only `later` should fire (g was unbound).
    registry
        .send_to_accumulator_waiting(
            "alpha",
            EndpointScope::untenanted(),
            serde_json::to_vec(&AlphaData { value: 9.0 }).unwrap(),
        )
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && later_fires.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(later_fires.load(Ordering::SeqCst), 1);
    assert_eq!(
        g_fires.load(Ordering::SeqCst),
        0,
        "unbound g should not fire"
    );

    // Cleanup: explicit reactor teardown after unbinding the last subscriber.
    scheduler
        .unbind_graph_from_reactor("later", TenantScope::untenanted())
        .await
        .unwrap();
    scheduler
        .unload_reactor("cloaci_t_0544_unbind_reactor", TenantScope::untenanted())
        .await
        .expect("unload_reactor with no subscribers should succeed");
}

/// `unload_reactor` rejects when subscribers are still bound — operators
/// must unbind first. The error message lists the offending subscribers so
/// the operator can act on it.
#[tokio::test]
async fn test_cloaci_t_0544_unload_reactor_rejects_with_subscribers() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphScheduler,
    };
    use cloacina::reactor::endpoints::EndpointRegistry;
    use cloacina::{ReactionMode, ReactorRegistration};
    use cloacina_computation_graph::CompiledGraphFn;

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry);

    let nop: CompiledGraphFn = Arc::new(|_cache: InputCache| {
        Box::pin(async { cloacina::computation_graph::GraphResult::completed(vec![]) })
    });
    let reactor_reg = ReactorRegistration {
        name: "cloaci_t_0544_busy_reactor".to_string(),
        accumulator_names: vec!["alpha".to_string()],
        accumulator_specs: vec![],
        reaction_mode: ReactionMode::WhenAny,
        criteria_accumulators: vec![],
        constructor: None,
    };
    let accs = || {
        vec![AccumulatorDeclaration {
            name: "alpha".to_string(),
            factory: Arc::new(TestAccumulatorFactory),
        }]
    };
    scheduler
        .load_graph_split(
            "subscriber_a".to_string(),
            nop.clone(),
            &reactor_reg,
            accs(),
            None,
        )
        .await
        .unwrap();
    scheduler
        .load_graph_split("subscriber_b".to_string(), nop, &reactor_reg, accs(), None)
        .await
        .unwrap();

    let err = scheduler
        .unload_reactor("cloaci_t_0544_busy_reactor", TenantScope::untenanted())
        .await
        .expect_err("unload_reactor with bound subscribers should reject");
    assert!(
        err.contains("subscriber_a") && err.contains("subscriber_b"),
        "error should list bound subscribers, got: {err}"
    );
    assert!(
        err.contains("unbind them first"),
        "error should hint at the recovery action, got: {err}"
    );

    // Reactor still running — unbind both subscribers explicitly, then
    // unload_reactor succeeds.
    scheduler
        .unbind_graph_from_reactor("subscriber_a", TenantScope::untenanted())
        .await
        .unwrap();
    scheduler
        .unbind_graph_from_reactor("subscriber_b", TenantScope::untenanted())
        .await
        .unwrap();
    scheduler
        .unload_reactor("cloaci_t_0544_busy_reactor", TenantScope::untenanted())
        .await
        .expect("unload_reactor should succeed once subscribers are unbound");
}

#[tokio::test]
async fn test_cloaci_t_0538_runtime_reactor_registry_shape() {
    // The `#[computation_graph]` and `#[reactor]` macros gate their
    // `inventory::submit!` entries with `#[cfg(not(test))]` for test
    // isolation, so we can't observe the emitted registrations here by
    // seeding from inventory. Instead, simulate what the macros would emit
    // and verify the Runtime registry surface.
    let rt = cloacina::Runtime::empty();

    rt.register_reactor("cloaci_t_0538_reactor_split".to_string(), || {
        cloacina::ReactorRegistration {
            name: "cloaci_t_0538_reactor_split".to_string(),
            accumulator_names: vec!["alpha".to_string()],
            accumulator_specs: vec![],
            reaction_mode: cloacina::ReactionMode::WhenAny,
            criteria_accumulators: vec![],
            constructor: None,
        }
    });

    assert_eq!(
        rt.reactor_names(),
        vec!["cloaci_t_0538_reactor_split".to_string()]
    );

    let reactor = rt.get_reactor("cloaci_t_0538_reactor_split").unwrap();
    assert_eq!(reactor.accumulator_names, vec!["alpha".to_string()]);
    assert_eq!(reactor.reaction_mode, cloacina::ReactionMode::WhenAny);
}

// =============================================================================
// CLOACINA-T-0540 M3: #[task(invokes = computation_graph(H))] end-to-end
// =============================================================================

/// Workflow task that invokes the trigger-less CG defined above.
/// User body is the pre-work (asserts the seeded input is present); the
/// macro-generated invocation runs after, and terminal outputs are routed
/// back into the task's output context under each terminal-node name.
#[cloacina_macros::task(
    id = "cloaci_t_0540_invoke_demo",
    invokes = computation_graph("cloaci_t_0538_triggerless_graph")
)]
async fn cloaci_t_0540_invoke_demo(
    context: &mut ::cloacina_workflow::Context<serde_json::Value>,
) -> Result<(), ::cloacina_workflow::TaskError> {
    // Pre-work: assert the seeded input is what we expect, and record that
    // the user body ran.
    assert_eq!(
        context.get("alpha_value").and_then(|v| v.as_f64()),
        Some(5.0)
    );
    let _ = context.insert("user_body_ran", serde_json::json!(true));
    Ok(())
}

async fn cloaci_t_0540_post_hook(
    context: &mut ::cloacina_workflow::Context<serde_json::Value>,
) -> Result<(), ::cloacina_workflow::TaskError> {
    // Inspect the merged context after the graph fired and tag the
    // post-hook ran.
    assert!(
        context.get("output").is_some(),
        "graph terminal must be present"
    );
    let _ = context.insert("post_hook_ran", serde_json::json!(true));
    Ok(())
}

#[cloacina_macros::task(
    id = "cloaci_t_0540_invoke_with_post",
    invokes = computation_graph("cloaci_t_0538_triggerless_graph"),
    post_invocation = cloaci_t_0540_post_hook,
)]
async fn cloaci_t_0540_invoke_with_post(
    context: &mut ::cloacina_workflow::Context<serde_json::Value>,
) -> Result<(), ::cloacina_workflow::TaskError> {
    let _ = context.insert("user_body_ran", serde_json::json!(true));
    Ok(())
}

#[tokio::test]
async fn test_cloaci_t_0540_task_post_invocation() {
    // Pre-body → graph invocation → post-invocation hook all run in order;
    // the post hook sees the merged context (graph terminal + pre-body
    // additions) and can append further state.
    use ::cloacina_workflow::{Context, Task};
    use serde_json::Value;

    let task = cloaci_t_0540_invoke_with_post_task();
    let mut ctx: Context<Value> = Context::new();
    ctx.insert("alpha_value", serde_json::json!(2.0)).unwrap();

    let out = task.execute(ctx).await.expect("task should succeed");

    assert_eq!(out.get("user_body_ran"), Some(&serde_json::json!(true)));
    assert_eq!(out.get("post_hook_ran"), Some(&serde_json::json!(true)));
    assert_eq!(out.get("output").unwrap()["value"], 3.0);
}

// A trigger-less graph whose terminal node panics. With the macro's
// `to_value(&result_var).unwrap_or_else(|_| panic!(...))` contract on
// trigger-less terminals, a panicking node propagates as a panic from the
// async task and surfaces as a TaskError::ExecutionFailed at the workflow
// boundary (executor catches panic in real workflows; in this isolated test
// we use catch_unwind on the Future).
#[cloacina_macros::computation_graph(graph = { entry -> boom })]
pub mod cloaci_t_0540_panicking_graph {
    use super::*;
    use cloacina::Context;
    use serde_json::Value;

    pub async fn entry(_ctx: &Context<Value>) -> ProcessedData {
        ProcessedData { result: 0.0 }
    }

    pub async fn boom(_input: &ProcessedData) -> ProcessedData {
        panic!("intentional graph node panic for T-0540 error-path test");
    }
}

#[cloacina_macros::task(
    id = "cloaci_t_0540_panicking_invoker",
    invokes = computation_graph("cloaci_t_0540_panicking_graph"),
)]
async fn cloaci_t_0540_panicking_invoker(
    _context: &mut ::cloacina_workflow::Context<serde_json::Value>,
) -> Result<(), ::cloacina_workflow::TaskError> {
    Ok(())
}

#[tokio::test]
async fn test_cloaci_t_0540_task_invokes_panicking_graph() {
    // Catch the panic from the graph node so the test asserts the failure
    // mode (panic propagation) without taking down the test harness. Real
    // workflow executors wrap task execution in `AssertUnwindSafe::catch_unwind`
    // and convert panics into TaskError::ExecutionFailed.
    use ::cloacina_workflow::{Context, Task};
    use futures::FutureExt;
    use serde_json::Value;
    use std::panic::AssertUnwindSafe;

    let task = cloaci_t_0540_panicking_invoker_task();
    let ctx: Context<Value> = Context::new();
    let result = AssertUnwindSafe(task.execute(ctx)).catch_unwind().await;
    assert!(
        result.is_err(),
        "task body that invokes a panicking graph should propagate the panic"
    );
}

#[tokio::test]
async fn test_cloaci_t_0540_task_invokes_trigger_less_graph() {
    // CLOACINA-T-0540 M3: a workflow task whose `invokes = computation_graph(H)` clause
    // points at a trigger-less graph. After execute():
    //  - the user body ran (left a marker in the context),
    //  - the graph fired against the same context and produced one terminal
    //    output, which the macro-generated invocation routed back into the
    //    output context under the terminal node's name (`output`).
    use ::cloacina_workflow::{Context, Task};
    use serde_json::Value;

    let task = cloaci_t_0540_invoke_demo_task();
    let mut ctx: Context<Value> = Context::new();
    ctx.insert("alpha_value", serde_json::json!(5.0)).unwrap();

    let out = task
        .execute(ctx)
        .await
        .expect("task with CG invocation should succeed");

    // User body ran first.
    assert_eq!(out.get("user_body_ran"), Some(&serde_json::json!(true)));

    // Graph terminal output landed under its node name.
    // entry: 5.0 + 1.0 = 6.0; output passes through as
    // OutputConfirmation { published: true, value: 6.0 }.
    let terminal = out
        .get("output")
        .expect("terminal node 'output' should be inserted into context");
    assert_eq!(terminal["published"], true);
    assert_eq!(terminal["value"], 6.0);
}

// ---------------------------------------------------------------------------
// CLOACINA-T-0921 — tenant is THE isolation boundary
// ---------------------------------------------------------------------------

/// Two tenants each load a reactor that declares an accumulator named
/// `t0921_shared`. Injecting as tenant A must fire ONLY A's graph, and
/// unloading A's reactor must leave B's alive and still firing.
///
/// Before CLOACINA-T-0921 `EndpointRegistry` keyed accumulators by bare name and
/// `register_accumulator` *appended* senders, so A's inject was broadcast into
/// B's boundary channel and `deregister_accumulator(name)` tore down both.
#[tokio::test]
async fn test_cloaci_t_0921_cross_tenant_accumulator_isolation() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphScheduler,
    };
    use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
    use cloacina::tenant_scope::TenantScope;
    use cloacina_computation_graph::CompiledGraphFn;
    use std::sync::atomic::{AtomicU32, Ordering};

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let a_fires = Arc::new(AtomicU32::new(0));
    let b_fires = Arc::new(AtomicU32::new(0));

    let mk_fn = |counter: Arc<AtomicU32>| -> CompiledGraphFn {
        Arc::new(move |_cache: InputCache| {
            let c = counter.clone();
            Box::pin(async move {
                c.fetch_add(1, Ordering::SeqCst);
                GraphResult::completed(vec![])
            })
        })
    };

    // Same accumulator name in both tenants; different reactor names.
    for (reactor, tenant) in [("t0921_rx_a", "acme"), ("t0921_rx_b", "globex")] {
        scheduler
            .load_reactor(
                reactor.to_string(),
                vec![AccumulatorDeclaration {
                    name: "t0921_shared".to_string(),
                    factory: Arc::new(TestAccumulatorFactory),
                }],
                cloacina::reactor::runtime::ReactionMode::WhenAny,
                cloacina::reactor::runtime::InputStrategy::Latest,
                Some(tenant.to_string()),
                vec![],
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("tenant {tenant} should load its own reactor: {e}"));
    }

    scheduler
        .bind_graph_to_reactor(
            "t0921_g_a".to_string(),
            "t0921_rx_a".to_string(),
            TenantScope::tenant("acme"),
            mk_fn(a_fires.clone()),
        )
        .await
        .unwrap();
    scheduler
        .bind_graph_to_reactor(
            "t0921_g_b".to_string(),
            "t0921_rx_b".to_string(),
            TenantScope::tenant("globex"),
            mk_fn(b_fires.clone()),
        )
        .await
        .unwrap();

    // ---- Inject as tenant A ----
    let delivered = registry
        .send_to_accumulator_waiting(
            "t0921_shared",
            EndpointScope::tenant("acme"),
            serde_json::to_vec(&AlphaData { value: 1.0 }).unwrap(),
        )
        .await
        .expect("tenant A's inject should resolve to its own accumulator");
    assert_eq!(
        delivered, 1,
        "exactly one recipient — tenant A's accumulator"
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && a_fires.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(a_fires.load(Ordering::SeqCst), 1, "tenant A's graph fired");
    assert_eq!(
        b_fires.load(Ordering::SeqCst),
        0,
        "tenant B must receive NOTHING from tenant A's inject"
    );

    // A tenant cannot reach the other tenant's accumulator by naming it.
    let mut initech = registry
        .send_to_accumulator_waiting(
            "t0921_shared",
            EndpointScope::tenant("initech"),
            serde_json::to_vec(&AlphaData { value: 2.0 }).unwrap(),
        )
        .await;
    assert!(
        initech.is_err(),
        "a third tenant must not resolve either tenant's accumulator"
    );

    // ---- Unload tenant A; tenant B survives ----
    scheduler
        .unload_graph("t0921_g_a", TenantScope::tenant("acme"))
        .await
        .unwrap();

    initech = registry
        .send_to_accumulator_waiting(
            "t0921_shared",
            EndpointScope::tenant("acme"),
            serde_json::to_vec(&AlphaData { value: 3.0 }).unwrap(),
        )
        .await;
    assert!(initech.is_err(), "tenant A's accumulator is gone");

    let delivered_b = registry
        .send_to_accumulator_waiting(
            "t0921_shared",
            EndpointScope::tenant("globex"),
            serde_json::to_vec(&AlphaData { value: 4.0 }).unwrap(),
        )
        .await
        .expect("tenant B's accumulator must survive tenant A's unload");
    assert_eq!(delivered_b, 1);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && b_fires.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        b_fires.load(Ordering::SeqCst),
        1,
        "tenant B's graph still fires after tenant A unloaded"
    );

    scheduler
        .unload_graph("t0921_g_b", TenantScope::tenant("globex"))
        .await
        .unwrap();
}

/// Two packages in the SAME tenant claiming one accumulator name is a LOUD
/// load-time rejection, not a silent cross-wire — and the rejected load leaves
/// nothing half-wired behind.
#[tokio::test]
async fn test_cloaci_t_0921_same_tenant_duplicate_accumulator_rejected() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphScheduler,
    };
    use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
    use cloacina::tenant_scope::TenantScope;

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let load = |reactor: &'static str| {
        let scheduler = &scheduler;
        async move {
            scheduler
                .load_reactor(
                    reactor.to_string(),
                    vec![AccumulatorDeclaration {
                        name: "t0921_contended".to_string(),
                        factory: Arc::new(TestAccumulatorFactory),
                    }],
                    cloacina::reactor::runtime::ReactionMode::WhenAny,
                    cloacina::reactor::runtime::InputStrategy::Latest,
                    Some("acme".to_string()),
                    vec![],
                    None,
                )
                .await
        }
    };

    load("t0921_first_rx").await.expect("first load wins");

    let err = load("t0921_second_rx")
        .await
        .expect_err("a second package in the same tenant must be rejected");
    assert!(
        err.contains("t0921_contended") && err.contains("acme"),
        "rejection must name the contended endpoint and the tenant: {err}"
    );
    assert!(
        err.contains("t0921_first_rx") && err.contains("t0921_second_rx"),
        "rejection must name both owners: {err}"
    );

    // The incumbent is untouched and still the only registration.
    assert_eq!(
        registry
            .accumulator_count("t0921_contended", EndpointScope::tenant("acme"))
            .await,
        1,
        "the rejected load must not have appended a second sender"
    );
    // And the rejected reactor left no endpoint behind.
    assert!(
        registry
            .get_reactor_handle("t0921_second_rx", EndpointScope::tenant("acme"))
            .await
            .is_none(),
        "the rejected load must unwind its reactor registration"
    );

    scheduler
        .unload_reactor("t0921_first_rx", TenantScope::tenant("acme"))
        .await
        .unwrap();
}

// CLOACINA-T-1189: `criteria = when_all(t1189_alpha)` on a reactor of two
// accumulators fires when `t1189_alpha` is new, and not on `t1189_beta`.
#[cloacina_macros::reactor(
    name = "t1189_subset_reactor",
    accumulators = [t1189_alpha, t1189_beta],
    criteria = when_all(t1189_alpha),
)]
pub struct T1189SubsetReactor;

#[tokio::test]
async fn test_t1189_when_all_of_one_accumulator_fires_on_that_accumulator() {
    use cloacina::computation_graph::packaging_bridge::dispatch_runtime_reactors_into_scheduler;
    use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
    use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
    use cloacina::tenant_scope::TenantScope;
    use cloacina_computation_graph::CompiledGraphFn;
    use std::sync::atomic::{AtomicU32, Ordering};

    // The registration the macro emitted, alone in a runtime.
    let registration = cloacina::Runtime::new()
        .get_reactor("t1189_subset_reactor")
        .expect("the #[reactor] macro registers the reactor");
    let runtime = cloacina::Runtime::empty();
    runtime.register_reactor("t1189_subset_reactor".to_string(), move || {
        registration.clone()
    });

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());
    dispatch_runtime_reactors_into_scheduler(&runtime, &scheduler, &[], None)
        .await
        .expect("the reactor loads");

    let fires = Arc::new(AtomicU32::new(0));
    let fires_inner = fires.clone();
    let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
        let fc = fires_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            GraphResult::completed(vec![])
        })
    });
    scheduler
        .bind_graph_to_reactor(
            "t1189_graph".to_string(),
            "t1189_subset_reactor".to_string(),
            TenantScope::untenanted(),
            graph_fn,
        )
        .await
        .unwrap();

    let send = |name: &'static str| {
        let registry = registry.clone();
        async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let sent = registry
                    .send_to_accumulator_waiting(
                        name,
                        EndpointScope::untenanted(),
                        serde_json::to_vec(&AlphaData { value: 1.0 }).unwrap(),
                    )
                    .await;
                if sent.is_ok() || std::time::Instant::now() > deadline {
                    return sent;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    };
    let wait_for = |want: u32| {
        let fires = fires.clone();
        async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline && fires.load(Ordering::SeqCst) < want {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            fires.load(Ordering::SeqCst)
        }
    };

    send("t1189_alpha").await.unwrap();
    assert_eq!(
        wait_for(1).await,
        1,
        "when_all(t1189_alpha) fires once t1189_alpha has a new value"
    );

    send("t1189_beta").await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(
        fires.load(Ordering::SeqCst),
        1,
        "t1189_beta is not in the criteria: a new value of it alone does not fire"
    );

    scheduler
        .unbind_graph_from_reactor("t1189_graph", TenantScope::untenanted())
        .await
        .unwrap();
    scheduler
        .unload_reactor("t1189_subset_reactor", TenantScope::untenanted())
        .await
        .unwrap();
}
