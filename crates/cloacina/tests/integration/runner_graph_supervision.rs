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

//! CLOACINA-T-1227: under `DefaultRunner`, a crashed accumulator restarts.
//!
//! The graph scheduler set on a runner is supervised: the runner starts the
//! scheduler's supervision loop, the same loop and backoff the server uses.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use cloacina::DefaultRunner;
use cloacina::computation_graph::accumulator::{
    AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender, accumulator_runtime,
};
use cloacina::computation_graph::reactor::{CompiledGraphFn, InputStrategy, ReactionCriteria};
use cloacina::computation_graph::registry::EndpointRegistry;
use cloacina::computation_graph::scheduler::{
    AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
    ComputationGraphDeclaration, ComputationGraphScheduler, ReactorDeclaration,
};
use cloacina::computation_graph::types::{GraphResult, InputCache, SourceName};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

struct Passthrough;

#[async_trait::async_trait]
impl cloacina::computation_graph::Accumulator for Passthrough {
    type Output = Vec<u8>;
    fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
        Some(event)
    }
}

/// The first accumulator task ends at once, as a crash does; later ones run.
struct CrashOnceFactory {
    spawns: Arc<AtomicU32>,
}

impl AccumulatorFactory for CrashOnceFactory {
    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(8);
        if self.spawns.fetch_add(1, Ordering::SeqCst) == 0 {
            return (socket_tx, tokio::spawn(async {}));
        }
        let ctx = AccumulatorContext {
            output: BoundarySender::new(boundary_tx, SourceName::new(&name)),
            name,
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
async fn default_runner_restarts_a_crashed_accumulator() {
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("runner.db").display());
    let runner = DefaultRunner::new(&url).await.expect("runner");

    let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
    runner.set_graph_scheduler(scheduler.clone()).await;

    let spawns = Arc::new(AtomicU32::new(0));
    let graph_fn: CompiledGraphFn =
        Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));
    scheduler
        .load_graph(ComputationGraphDeclaration {
            name: "supervised_graph".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(CrashOnceFactory {
                    spawns: spawns.clone(),
                }),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionCriteria::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: None,
            reactor_name: None,
            topology: None,
        })
        .await
        .expect("load graph");

    // One supervision tick (5 s) and the first backoff (1 s), with room.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while spawns.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let seen = spawns.load(Ordering::SeqCst);

    scheduler.shutdown_all().await;
    runner.shutdown().await.expect("runner shutdown");

    assert!(
        seen >= 2,
        "the crashed accumulator should be spawned again; spawns: {}",
        seen
    );
}
