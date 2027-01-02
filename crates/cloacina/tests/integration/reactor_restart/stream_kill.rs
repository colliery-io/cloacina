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

//! CLOACINA-T-1794: a kill of the process (SIGKILL) loses no event of a stream
//! source.
//!
//! The test starts its own test program again as the process to kill. The
//! child runs a graph with a stream source on a file. Each line of the file is
//! one event. The source keeps its position in one more file, as a consumer
//! group keeps its offset in a broker.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use cloacina::accumulator::{
    Accumulator, AccumulatorContext, AccumulatorError, AccumulatorRuntimeConfig, BoundarySender,
    CheckpointHandle, EventSource, SourceAck, accumulator_runtime_with_source,
};
use cloacina::computation_graph::scheduler::{
    AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
    ComputationGraphDeclaration, ComputationGraphScheduler, ReactorDeclaration,
};
use cloacina::reactor::endpoints::EndpointRegistry;
use cloacina::reactor::{CompiledGraphFn, InputStrategy, ReactionMode};
use cloacina::tenant_scope::TenantScope;
use cloacina_computation_graph::{GraphResult, InputCache, SourceName};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::{Backend, Place, Store, on_each_backend};

/// The folder of the topic. Only the child process has this variable.
const FOLDER: &str = "CLOACINA_T1794_FOLDER";
const URL: &str = "CLOACINA_T1794_URL";
const SCHEMA: &str = "CLOACINA_T1794_SCHEMA";
const STRATEGY: &str = "CLOACINA_T1794_STRATEGY";
/// Set when the graph function does not end.
const HANGS: &str = "CLOACINA_T1794_HANGS";

/// The topic, the position of its reader, and the events that the graph ran
/// on.
#[derive(Clone)]
struct Topic(PathBuf);

impl Topic {
    fn lines(&self, file: &str) -> Vec<u64> {
        let text = std::fs::read_to_string(self.0.join(file)).unwrap_or_default();
        // The last line can be half written.
        let end = text.rfind('\n').map_or(0, |at| at + 1);
        text[..end].lines().map(|l| l.parse().unwrap()).collect()
    }

    fn append(&self, file: &str, line: u64) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.0.join(file))
            .unwrap();
        file.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    fn events(&self) -> Vec<u64> {
        self.lines("topic")
    }

    fn ran(&self) -> Vec<u64> {
        self.lines("ran")
    }

    /// How many events the source told its broker to skip at the next start.
    fn committed(&self) -> u64 {
        self.lines("committed").last().copied().unwrap_or(0)
    }
}

/// The stream source on the topic.
struct TopicSource {
    topic: Topic,
    first: u64,
}

struct TopicAck {
    topic: Topic,
    first: u64,
}

impl SourceAck for TopicAck {
    fn durable(&self, count: u64) {
        self.topic.append("committed", self.first + count);
    }
}

#[async_trait::async_trait]
impl EventSource for TopicSource {
    async fn run(
        self,
        events: mpsc::Sender<Vec<u8>>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), AccumulatorError> {
        let mut next = self.first as usize;
        loop {
            for event in self.topic.events().into_iter().skip(next) {
                next += 1;
                let _ = events.send(event.to_string().into_bytes()).await;
            }
            tokio::select! {
                _ = shutdown.changed() => return Ok(()),
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
    }

    fn ack(&self) -> Option<Arc<dyn SourceAck>> {
        Some(Arc::new(TopicAck {
            topic: self.topic.clone(),
            first: self.first,
        }))
    }
}

struct Forward;

#[async_trait::async_trait]
impl Accumulator for Forward {
    type Output = Vec<u8>;
    fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
        Some(event)
    }
}

/// The accumulator of the graph. It wires the runtime as the factory of a
/// provider stream does.
struct TopicFactory(Topic);

impl AccumulatorFactory for TopicFactory {
    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(16);
        let ctx = AccumulatorContext {
            output: BoundarySender::with_freshness(
                boundary_tx,
                SourceName::new(&name),
                config.freshness,
            ),
            checkpoint: config
                .dal
                .map(|dal| CheckpointHandle::new(dal, config.graph_name, name.clone())),
            name,
            shutdown: shutdown_rx,
            health: config.health_tx,
        };
        let source = TopicSource {
            first: self.0.committed(),
            topic: self.0.clone(),
        };
        let task = tokio::spawn(accumulator_runtime_with_source(
            Forward,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
            source,
        ));
        (socket_tx, task)
    }
}

/// The process that the tests kill. In a usual test run, it does nothing.
#[test]
fn the_process_to_kill() {
    let Ok(folder) = std::env::var(FOLDER) else {
        return;
    };
    let topic = Topic(PathBuf::from(folder));
    let place = Place {
        url: std::env::var(URL).unwrap(),
        schema: std::env::var(SCHEMA).ok(),
    };
    let strategy = match std::env::var(STRATEGY).unwrap().as_str() {
        "sequential" => InputStrategy::Sequential,
        _ => InputStrategy::Latest,
    };
    let hangs = std::env::var(HANGS).is_ok();
    let stop = topic.clone();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async move {
        let scheduler =
            ComputationGraphScheduler::with_dal(EndpointRegistry::new(), place.open().await);
        let ran = topic.clone();
        let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let ran = ran.clone();
            Box::pin(async move {
                let event = cache.get::<Vec<u8>>("events").unwrap().unwrap();
                ran.append("ran", String::from_utf8(event).unwrap().parse().unwrap());
                if hangs {
                    std::future::pending::<()>().await;
                }
                GraphResult::completed(vec![])
            })
        });
        scheduler
            .load_graph(ComputationGraphDeclaration {
                name: "stream_kill".to_string(),
                accumulators: vec![AccumulatorDeclaration {
                    name: "events".to_string(),
                    factory: Arc::new(TopicFactory(topic)),
                }],
                reactor: ReactorDeclaration {
                    criteria: ReactionMode::WhenAny,
                    strategy,
                    graph_fn,
                    constructor: None,
                },
                tenant_id: None,
                reactor_name: Some("stream_kill_rx".to_string()),
                topology: None,
            })
            .await
            .unwrap();
        // The parent kills the process, or asks for a stop. The limit is for a
        // parent that died.
        for _ in 0..12_000 {
            match stop.lines("stop").first() {
                Some(1) => return scheduler.shutdown_all().await,
                Some(_) => {
                    let scope = TenantScope::untenanted();
                    return scheduler.unload_graph("stream_kill", scope).await.unwrap();
                }
                None => {}
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
}

/// The child process. A drop kills it.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        // SIGKILL: no code of the child runs after it.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Process {
    fn start(folder: &Path, place: &Place, strategy: &str, hangs: bool) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "reactor_restart::stream_kill::the_process_to_kill",
            ])
            .env(FOLDER, folder)
            .env(URL, &place.url)
            .env(STRATEGY, strategy)
            .stdout(Stdio::null());
        if let Some(ref schema) = place.schema {
            child.env(SCHEMA, schema);
        }
        if hangs {
            child.env(HANGS, "1");
        }
        Self(child.spawn().unwrap())
    }

    fn kill(self) {
        drop(self);
    }

    /// Ends the process as a stop of the server does (`how` 1), or after an
    /// unload of the graph (2).
    fn stop(mut self, topic: &Topic, how: u64) {
        topic.append("stop", how);
        assert!(self.0.wait().unwrap().success());
        std::fs::remove_file(topic.0.join("stop")).unwrap();
    }
}

fn until(what: &str, topic: &Topic, ready: impl Fn(&Topic) -> bool) {
    for _ in 0..1200 {
        if ready(topic) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!(
        "timed out: {what}. Ran {:?}, committed {}",
        topic.ran(),
        topic.committed()
    );
}

/// The graph runs on event 1 and does not end. The source commits the events 2
/// to 5 in that time. Then a kill. Gives what the graph ran on in the second
/// process, when it ran on event 5.
fn run_after_a_kill(backend: Backend, strategy: &str) -> Vec<u64> {
    let store = Store::new(backend);
    let folder = tempfile::tempdir().unwrap();
    let topic = Topic(folder.path().to_path_buf());

    topic.append("topic", 1);
    let first = Process::start(folder.path(), &store.place, strategy, true);
    until("the graph runs on event 1", &topic, |t| t.ran() == [1]);
    for event in 2..=5 {
        topic.append("topic", event);
    }
    until("the source commits each event", &topic, |t| {
        t.committed() == 5
    });
    first.kill();
    assert_eq!(topic.ran(), [1]);

    let second = Process::start(folder.path(), &store.place, strategy, false);
    until("the graph runs on event 5", &topic, |t| {
        t.ran()[1..].contains(&5)
    });
    second.kill();
    topic.ran()[1..].to_vec()
}

fn a_kill_loses_no_event_of_a_sequential_reactor(backend: Backend) {
    assert_eq!(run_after_a_kill(backend, "sequential"), [1, 2, 3, 4, 5]);
}

/// A `latest` reactor runs on the newest event.
fn a_kill_does_not_lose_the_newest_event_of_a_latest_reactor(backend: Backend) {
    assert_eq!(run_after_a_kill(backend, "latest"), [5]);
}

/// A stop of the process loses no event and runs none two times. The source
/// learns of the last events before it ends.
fn a_stop_runs_each_event_one_time(backend: Backend) {
    each_event_runs_one_time(backend, 1);
}

fn an_unload_runs_each_event_one_time(backend: Backend) {
    each_event_runs_one_time(backend, 2);
}

fn each_event_runs_one_time(backend: Backend, how: u64) {
    let store = Store::new(backend);
    let folder = tempfile::tempdir().unwrap();
    let topic = Topic(folder.path().to_path_buf());
    let first = Process::start(folder.path(), &store.place, "sequential", false);
    for event in 1..=200 {
        topic.append("topic", event);
    }
    until("the graph runs", &topic, |t| !t.ran().is_empty());
    first.stop(&topic, how);

    let second = Process::start(folder.path(), &store.place, "sequential", false);
    until("the graph runs on event 200", &topic, |t| {
        t.ran().contains(&200)
    });
    second.kill();
    assert_eq!(topic.ran(), (1..=200).collect::<Vec<_>>());
}

on_each_backend!(
    a_kill_loses_no_event_of_a_sequential_reactor,
    a_kill_does_not_lose_the_newest_event_of_a_latest_reactor,
    a_stop_runs_each_event_one_time,
    an_unload_runs_each_event_one_time,
);
