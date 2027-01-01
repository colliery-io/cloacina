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

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cloacina::accumulator::{
    AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender, accumulator_runtime,
};
use cloacina::computation_graph::packaging_bridge::{
    PollClosure, declaration_with_graph_fn, register_polling_accumulator_builder,
};
use cloacina::computation_graph::scheduler::{
    AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig, ComputationGraphScheduler,
};
use cloacina::computation_graph::types::{GraphResult, SourceName};
use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
use cloacina::reactor::runtime::{InputStrategy, ManualCommand, ReactionMode};
use cloacina::runner::DefaultRunner;
use cloacina::*;
use cloacina_workflow_plugin::{AccumulatorDeclarationEntry, GraphPackageMetadata};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

static RUNS: AtomicU32 = AtomicU32::new(0);
/// The context of each run of `reactor_reader_wf`.
static READ: Mutex<Vec<HashMap<String, Value>>> = Mutex::new(Vec::new());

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

const READER: &str = "reactor_reader_wf";
const READ_TASK: &str = "read_firing";

#[derive(Debug)]
struct ReadTask;

#[async_trait::async_trait]
impl Task for ReadTask {
    async fn execute(&self, context: Context<Value>) -> Result<Context<Value>, TaskError> {
        READ.lock().unwrap().push(context.data().clone());
        Ok(context)
    }
    fn id(&self) -> &str {
        READ_TASK
    }
    fn dependencies(&self) -> &[TaskNamespace] {
        &[]
    }
}

/// A runner on a SQLite database in `dir`, with one workflow of one task.
async fn runner_with(
    dir: &tempfile::TempDir,
    workflow: &str,
    task: &str,
    make: fn() -> Arc<dyn Task>,
) -> DefaultRunner {
    let url = format!("sqlite://{}", dir.path().join("runner.db").display());
    let built = Workflow::builder(workflow)
        .add_task(make())
        .unwrap()
        .build()
        .unwrap();
    let runtime = cloacina::Runtime::empty();
    runtime.register_task(
        TaskNamespace::new(built.tenant(), built.package(), built.name(), task),
        make,
    );
    runtime.register_workflow(workflow.to_string(), move || built.clone());
    DefaultRunner::builder()
        .database_url(&url)
        .runtime(runtime)
        .build()
        .await
        .expect("runner")
}

struct Passthrough;

#[async_trait::async_trait]
impl cloacina::accumulator::Accumulator for Passthrough {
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
    let runner = runner_with(&dir, WORKFLOW, TASK, || {
        Arc::new(CountTask {
            dependencies: Vec::new(),
        })
    })
    .await;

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
            ReactionMode::WhenAny,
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

/// CLOACINA-T-1727: a workflow reads the value of each kind of packaged
/// accumulator as JSON, in its `when` and in its context.
#[tokio::test]
async fn a_subscribed_workflow_reads_each_packaged_source_as_json() {
    register_polling_accumulator_builder(Box::new(|name| {
        (name == "rate").then(|| -> PollClosure { Arc::new(|| Some(br#"{"n": 7}"#.to_vec())) })
    }));
    let dir = tempfile::TempDir::new().unwrap();
    let runner = runner_with(&dir, READER, READ_TASK, || Arc::new(ReadTask)).await;
    let registry = EndpointRegistry::new();
    let scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));
    runner.set_graph_scheduler(scheduler.clone()).await;

    let accumulator =
        |name: &str, kind: &str, config: &[(&str, &str)]| AccumulatorDeclarationEntry {
            name: name.to_string(),
            accumulator_type: kind.to_string(),
            config: config
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        };
    let package = GraphPackageMetadata {
        graph_name: "pricing_graph".to_string(),
        package_name: "pricing".to_string(),
        reaction_mode: "when_all".to_string(),
        input_strategy: "latest".to_string(),
        accumulators: vec![
            accumulator("quote", "passthrough", &[]),
            accumulator("window", "state", &[("capacity", "3")]),
            accumulator("lots", "batch", &[("max_buffer_size", "2")]),
            accumulator("rate", "polling", &[("interval", "1s")]),
        ],
        trigger_reactor: Some("pricing_reactor".to_string()),
        graph_data_json: None,
    };
    let graph = declaration_with_graph_fn(
        &package,
        Arc::new(|_| Box::pin(async { GraphResult::completed(vec![]) })),
        None,
    )
    .expect("declaration");

    runner
        .subscribe_workflow_to_reactor(
            "pricing_reactor",
            READER,
            None,
            Some(
                "payload.quote.price > 100 && payload.quote.region == 'us-east' \
                 && payload.window[0].v == 1 && size(payload.lots) == 2 && payload.rate.n == 7",
            ),
        )
        .await
        .expect("subscribe");
    scheduler.load_graph(graph).await.expect("load graph");

    let quote = json!({"price": 150, "region": "us-east"});
    for (source, event) in [
        ("window", json!({"v": 1})),
        ("lots", json!({"v": 1})),
        ("lots", json!({"v": 2})),
        ("quote", quote.clone()),
    ] {
        registry
            .send_to_accumulator_waiting(
                source,
                EndpointScope::of(None),
                serde_json::to_vec(&event).unwrap(),
            )
            .await
            .expect("event");
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while READ.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    scheduler.shutdown_all().await;
    runner.shutdown().await.expect("runner shutdown");

    let read = READ.lock().unwrap();
    let context = read.first().expect("the firing starts the workflow");
    assert_eq!(context["quote"], quote);
    assert_eq!(context["window"], json!([{"v": 1}]));
    assert_eq!(context["lots"], json!([{"v": 1}, {"v": 2}]));
    assert_eq!(context["rate"], json!({"n": 7}));
}

/// The typed boundary of [`TypedFactory`].
#[derive(serde::Serialize, serde::Deserialize)]
struct Quote {
    price: f64,
    region: String,
}

struct Quotes;

#[async_trait::async_trait]
impl cloacina::accumulator::Accumulator for Quotes {
    type Output = Quote;
    fn process(&mut self, event: Vec<u8>) -> Option<Quote> {
        serde_json::from_slice(&event).ok()
    }
}

/// A factory of a user, whose boundary is a [`Quote`]. `gives_json`: it
/// implements `boundary_to_json`.
struct TypedFactory {
    gives_json: bool,
}

impl AccumulatorFactory for TypedFactory {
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
        let runtime = AccumulatorRuntimeConfig::default();
        let handle = tokio::spawn(accumulator_runtime(Quotes, ctx, socket_rx, runtime));
        (socket_tx, handle)
    }

    fn boundary_to_json(&self, boundary: &[u8]) -> Option<Value> {
        if !self.gives_json {
            return None;
        }
        let quote: Quote = cloacina::computation_graph::types::deserialize(boundary).ok()?;
        serde_json::to_value(quote).ok()
    }
}

const TYPED_READER: &str = "typed_reader_wf";
static TYPED_RUNS: Mutex<Vec<HashMap<String, Value>>> = Mutex::new(Vec::new());

#[derive(Debug)]
struct TypedReadTask;

#[async_trait::async_trait]
impl Task for TypedReadTask {
    async fn execute(&self, context: Context<Value>) -> Result<Context<Value>, TaskError> {
        TYPED_RUNS.lock().unwrap().push(context.data().clone());
        Ok(context)
    }
    fn id(&self) -> &str {
        READ_TASK
    }
    fn dependencies(&self) -> &[TaskNamespace] {
        &[]
    }
}

/// CLOACINA-T-1737: a `when` reads a field of a typed boundary when the factory
/// gives its JSON. When it does not, the subscription keeps an error that names
/// the source and the way to give it.
#[tokio::test]
async fn a_when_reads_a_typed_boundary_whose_factory_gives_json() {
    let dir = tempfile::TempDir::new().unwrap();
    let runner = runner_with(&dir, TYPED_READER, READ_TASK, || Arc::new(TypedReadTask)).await;
    let registry = EndpointRegistry::new();
    let scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));
    runner.set_graph_scheduler(scheduler.clone()).await;

    for (reactor, source, gives_json) in [
        ("typed_json_rx", "json_quote", true),
        ("typed_hex_rx", "hex_quote", false),
    ] {
        scheduler
            .load_reactor(
                reactor.to_string(),
                vec![AccumulatorDeclaration {
                    name: source.to_string(),
                    factory: Arc::new(TypedFactory { gives_json }),
                }],
                ReactionMode::WhenAny,
                InputStrategy::Latest,
                None,
                vec![],
                None,
            )
            .await
            .expect("load reactor");
        let when = format!("payload.{source}.price > 100.0");
        runner
            .subscribe_workflow_to_reactor(reactor, TYPED_READER, None, Some(when.as_str()))
            .await
            .expect("subscribe");
        registry
            .send_to_accumulator_waiting(
                source,
                EndpointScope::of(None),
                br#"{"price": 150.0, "region": "us-east"}"#.to_vec(),
            )
            .await
            .expect("event");
    }

    let mut error = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while (TYPED_RUNS.lock().unwrap().is_empty() || error.is_none())
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
        error = runner
            .dal()
            .reactor_subscriptions()
            .list_all_enabled()
            .await
            .expect("subscriptions")
            .into_iter()
            .find(|sub| sub.reactor_name == "typed_hex_rx")
            .and_then(|sub| sub.last_predicate_error);
    }
    scheduler.shutdown_all().await;
    runner.shutdown().await.expect("runner shutdown");

    let runs = TYPED_RUNS.lock().unwrap();
    assert_eq!(runs.len(), 1, "only the JSON source starts the workflow");
    assert_eq!(
        runs[0]["json_quote"],
        json!({"price": 150.0, "region": "us-east"})
    );
    let error = error.expect("the `when` on the hex source fails");
    assert!(
        error.contains("'hex_quote' of the reactor 'typed_hex_rx' is a hex string")
            && error.contains("boundary_to_json"),
        "{error}"
    );
}
