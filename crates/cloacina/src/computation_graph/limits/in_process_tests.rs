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

//! CLOACINA-T-1380: each size limit on a reactor that runs in process, with
//! its state in a database (embedded use, a server with single trust). The
//! tests make the scheduler as those hosts make it, with no graph runner.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cloacina_computation_graph::{CompiledGraphFn, GraphResult, InputCache};

use super::ReactorLimits;
use crate::computation_graph::embedded::EmbeddedGraph;
use crate::computation_graph::packaging_bridge::PassthroughAccumulatorFactory;
use crate::computation_graph::reactor::{InputStrategy, ReactionCriteria};
use crate::computation_graph::registry::{EndpointRegistry, EndpointScope};
use crate::computation_graph::scheduler::{
    AccumulatorDeclaration, ComputationGraphDeclaration, ComputationGraphScheduler,
    ReactorDeclaration,
};
use crate::dal::unified::DAL;
use crate::database::Database;

const GRAPH: &str = "limits_in_process";
/// The name of the reactor of a graph that names none: the key of its state.
const REACTOR: &str = "__Reactor_limits_in_process";
const ACCUMULATOR: &str = "events";

async fn dal() -> DAL {
    let url = format!(
        "file:limits_in_process_{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4().simple()
    );
    let db = Database::new(&url, "", 5);
    db.run_migrations().await.expect("migrations");
    DAL::new(db)
}

/// A graph with one passthrough accumulator. Each firing adds one to the
/// count and waits for a permit of `gate`.
fn declaration(
    strategy: InputStrategy,
    gate: Arc<tokio::sync::Semaphore>,
) -> (ComputationGraphDeclaration, Arc<AtomicUsize>) {
    let fires = Arc::new(AtomicUsize::new(0));
    let fires_in_graph = fires.clone();
    let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
        let fires = fires_in_graph.clone();
        let gate = gate.clone();
        Box::pin(async move {
            fires.fetch_add(1, Ordering::SeqCst);
            gate.acquire().await.expect("gate").forget();
            GraphResult::completed(vec![])
        })
    });
    let decl = ComputationGraphDeclaration {
        name: GRAPH.to_string(),
        accumulators: vec![AccumulatorDeclaration {
            name: ACCUMULATOR.to_string(),
            factory: Arc::new(PassthroughAccumulatorFactory),
        }],
        reactor: ReactorDeclaration {
            criteria: ReactionCriteria::WhenAny,
            strategy,
            graph_fn,
            constructor: None,
        },
        tenant_id: None,
        reactor_name: None,
        topology: None,
    };
    (decl, fires)
}

fn open_gate() -> Arc<tokio::sync::Semaphore> {
    Arc::new(tokio::sync::Semaphore::new(1_000_000))
}

/// An event of `bytes` bytes of JSON text.
fn event(bytes: usize) -> Vec<u8> {
    serde_json::to_vec(&"x".repeat(bytes - 2)).expect("event")
}

async fn until(what: &str, mut ready: impl AsyncFnMut() -> bool) {
    for _ in 0..200 {
        if ready().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out: {what}");
}

/// The value limit: an embedded reactor with the default limits drops an
/// event over 8 KiB and goes on. With the limit off, it takes the same event.
#[tokio::test]
async fn an_in_process_reactor_drops_a_value_over_the_default_limit() {
    let (decl, fires) = declaration(InputStrategy::Latest, open_gate());
    let graph = EmbeddedGraph::spawn(decl).await.expect("spawn");
    assert_eq!(graph.scheduler().limits(), ReactorLimits::DEFAULT);

    graph
        .push_raw(ACCUMULATOR, event(8 * 1024 + 1))
        .await
        .expect("push");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        fires.load(Ordering::SeqCst),
        0,
        "a value over the limit does not reach the reactor"
    );
    // The stream goes on: a value within the limit fires the reactor.
    graph.push_raw(ACCUMULATOR, event(100)).await.expect("push");
    until("the small value fires", async || {
        fires.load(Ordering::SeqCst) == 1
    })
    .await;
    graph.shutdown().await;

    // The setting to raise: with the value limit off the event is taken.
    let (decl, fires) = declaration(InputStrategy::Latest, open_gate());
    let limits = ReactorLimits {
        value_max_bytes: 0,
        ..ReactorLimits::DEFAULT
    };
    let graph = EmbeddedGraph::spawn_with_limits(decl, limits)
        .await
        .expect("spawn");
    graph
        .push_raw(ACCUMULATOR, event(8 * 1024 + 1))
        .await
        .expect("push");
    until("the large value fires with the limit off", async || {
        fires.load(Ordering::SeqCst) == 1
    })
    .await;
    graph.shutdown().await;
}

/// The queue cap: a `sequential` reactor in process takes no new value at
/// the cap of its queue, and drops none.
#[tokio::test]
async fn an_in_process_sequential_reactor_stops_at_its_queue_cap_and_drops_nothing() {
    let dal = dal().await;
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::with_dal(registry.clone(), dal.clone()).with_limits(
        ReactorLimits {
            queue_max_bytes: 100,
            ..ReactorLimits::DEFAULT
        },
    );
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (decl, fires) = declaration(InputStrategy::Sequential, gate.clone());
    scheduler.load_graph(decl).await.expect("load");

    // Ten values of 30 bytes: 300 bytes, three times the cap. The first
    // firing waits at the gate while the accumulator emits all ten.
    for _ in 0..10 {
        registry
            .send_to_accumulator(ACCUMULATOR, EndpointScope::of(None), event(30))
            .await
            .expect("push");
    }
    until("the accumulator has emitted the ten values", async || {
        dal.checkpoint()
            .load_boundary(REACTOR, ACCUMULATOR)
            .await
            .expect("read")
            .is_some_and(|(_, sequence)| sequence == 10)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The first firing ends: the reactor writes its row, with the queue as
    // it is then. With no cap the queue has the nine other values.
    gate.add_permits(1);
    until("the second firing starts", async || {
        fires.load(Ordering::SeqCst) == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fires.load(Ordering::SeqCst), 2);
    let (_, _, queue) = dal
        .checkpoint()
        .load_reactor_state(REACTOR)
        .await
        .expect("read")
        .expect("the reactor's row");
    let queued: Vec<serde_json::Value> =
        serde_json::from_slice(&queue.expect("a queue")).expect("queue JSON");
    assert!(
        !queued.is_empty() && queued.len() <= 4,
        "the queue stops near its cap of 100 bytes: {} values",
        queued.len()
    );

    // The firings run: every value is taken, none was dropped.
    gate.add_permits(1_000);
    until("each of the ten values fires", async || {
        fires.load(Ordering::SeqCst) == 10
    })
    .await;
    scheduler.shutdown_all().await;
}

/// The checkpoint maximum: the scheduler does not write the state of a
/// reactor to the database when the state is over the maximum. The reactor
/// continues to run, and the scheduler has the size and the largest
/// accumulator. The scheduler writes the state again when it fits.
#[tokio::test]
async fn an_in_process_reactor_does_not_store_a_state_over_the_checkpoint_maximum() {
    let dal = dal().await;
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::with_dal(registry.clone(), dal.clone()).with_limits(
        ReactorLimits {
            value_max_bytes: 0,
            checkpoint_warn_bytes: 300,
            checkpoint_max_bytes: 600,
            queue_max_bytes: 0,
        },
    );
    let (decl, fires) = declaration(InputStrategy::Latest, open_gate());
    scheduler.load_graph(decl).await.expect("load");
    let stored_boundary = async || {
        dal.checkpoint()
            .load_boundary(REACTOR, ACCUMULATOR)
            .await
            .expect("read")
            .map(|(data, _)| data.len())
    };
    let push = async |bytes: usize| {
        registry
            .send_to_accumulator(ACCUMULATOR, EndpointScope::of(None), event(bytes))
            .await
            .expect("push");
    };

    // Within the limits: stored.
    push(40).await;
    until("the small state is stored", async || {
        fires.load(Ordering::SeqCst) == 1 && stored_boundary().await == Some(48)
    })
    .await;
    assert_eq!(scheduler.checkpoint_over_max(None, REACTOR), None);

    // Over the maximum: the reactor fires, and nothing of it is written.
    push(2_000).await;
    until("the reactor is over the maximum", async || {
        fires.load(Ordering::SeqCst) == 2 && scheduler.checkpoint_over_max(None, REACTOR).is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let over = scheduler
        .checkpoint_over_max(None, REACTOR)
        .expect("over the maximum");
    assert!(over.bytes > 2_000, "{over:?}");
    assert_eq!(over.max_bytes, 600);
    assert_eq!(over.largest_accumulators[0].name, ACCUMULATOR);
    assert_eq!(
        stored_boundary().await,
        Some(48),
        "the boundary of the large value is not in the database"
    );

    // It fits again: the state is stored, and the record is gone.
    push(50).await;
    until("the state is stored again", async || {
        fires.load(Ordering::SeqCst) == 3
            && stored_boundary().await == Some(58)
            && scheduler.checkpoint_over_max(None, REACTOR).is_none()
    })
    .await;
    scheduler.shutdown_all().await;
}
