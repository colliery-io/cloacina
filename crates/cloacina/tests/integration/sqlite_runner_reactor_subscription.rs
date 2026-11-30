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

//! CLOACINA-T-1224: under `DefaultRunner`, a live reactor's firing starts
//! the workflow that `subscribe_workflow_to_reactor` subscribed.
//!
//! The scheduler set with `set_graph_scheduler` gets the runner's database
//! and tenant, so its reactors write `reactor_firings` rows, and the
//! runner's reactor poll starts the subscribed workflow.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use cloacina::computation_graph::accumulator::{
    AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender, accumulator_runtime,
};
use cloacina::computation_graph::reactor::{InputStrategy, ManualCommand, ReactionCriteria};
use cloacina::computation_graph::registry::{EndpointRegistry, EndpointScope};
use cloacina::computation_graph::scheduler::{
    AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig, ComputationGraphScheduler,
};
use cloacina::computation_graph::types::SourceName;
use cloacina::runner::DefaultRunner;
use cloacina::*;
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

static RUNS: AtomicU32 = AtomicU32::new(0);

const WORKFLOW: &str = "reactor_subscriber_wf";
const TASK: &str = "count_firing";
const REACTOR: &str = "subscription_rx";

#[derive(Debug)]
struct CountTask {
    dependencies: Vec<TaskNamespace>,
}

#[async_trait::async_trait]
impl Task for CountTask {
    async fn execute(&self, context: Context<Value>) -> Result<Context<Value>, TaskError> {
        RUNS.fetch_add(1, Ordering::SeqCst);
        Ok(context)
    }
    fn id(&self) -> &str {
        TASK
    }
    fn dependencies(&self) -> &[TaskNamespace] {
        &self.dependencies
    }
}

struct Passthrough;

#[async_trait::async_trait]
impl cloacina::computation_graph::Accumulator for Passthrough {
    type Output = Vec<u8>;
    fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
        Some(event)
    }
}

struct PassthroughFactory;

impl AccumulatorFactory for PassthroughFactory {
    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(8);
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
async fn a_live_reactor_firing_starts_the_subscribed_workflow() {
    RUNS.store(0, Ordering::SeqCst);
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("runner.db").display());

    let workflow = Workflow::builder(WORKFLOW)
        .add_task(Arc::new(CountTask {
            dependencies: Vec::new(),
        }))
        .unwrap()
        .build()
        .unwrap();
    let runtime = cloacina::Runtime::empty();
    runtime.register_task(
        TaskNamespace::new(workflow.tenant(), workflow.package(), workflow.name(), TASK),
        || {
            Arc::new(CountTask {
                dependencies: Vec::new(),
            }) as Arc<dyn Task>
        },
    );
    runtime.register_workflow(WORKFLOW.to_string(), {
        let workflow = workflow.clone();
        move || workflow.clone()
    });

    let runner = DefaultRunner::builder()
        .database_url(&url)
        .runtime(runtime)
        .build()
        .await
        .expect("runner");

    let registry = EndpointRegistry::new();
    let scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));
    runner.set_graph_scheduler(scheduler.clone()).await;

    scheduler
        .load_reactor(
            REACTOR.to_string(),
            vec![AccumulatorDeclaration {
                name: "quote".to_string(),
                factory: Arc::new(PassthroughFactory),
            }],
            ReactionCriteria::WhenAny,
            InputStrategy::Latest,
            None,
            vec![],
            None,
        )
        .await
        .expect("load reactor");

    runner
        .subscribe_workflow_to_reactor(REACTOR, WORKFLOW, None, None)
        .await
        .expect("subscribe");

    registry
        .send_to_reactor(REACTOR, EndpointScope::of(None), ManualCommand::ForceFire)
        .await
        .expect("force fire");

    // The reactor poll runs each second by default; give it room.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while RUNS.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let runs = RUNS.load(Ordering::SeqCst);

    scheduler.shutdown_all().await;
    runner.shutdown().await.expect("runner shutdown");

    assert!(
        runs >= 1,
        "the subscribed workflow should run after the reactor fires; runs: {runs}"
    );
}
