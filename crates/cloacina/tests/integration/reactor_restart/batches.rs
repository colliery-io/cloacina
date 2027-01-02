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

//! CLOACINA-T-1792: the events of a batch accumulator over a restart of the
//! process. Each process is a tokio runtime. A kill drops the runtime with no
//! shutdown signal.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cloacina_computation_graph::{GraphError, GraphResult, InputCache};

use cloacina::computation_graph::packaging_bridge::{
    BatchAccumulatorFactory, PassthroughAccumulatorFactory,
};
use cloacina::computation_graph::scheduler::{
    AccumulatorDeclaration, ComputationGraphDeclaration, ComputationGraphScheduler,
    ReactorDeclaration,
};
use cloacina::dal::unified::DAL;
use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
use cloacina::reactor::{CompiledGraphFn, InputStrategy, ReactionMode};

use super::{Backend, Place, Store, on_each_backend};

/// The name of the reactor of the graph: the key of its state.
const REACTOR: &str = "batch_restart_rx";
/// A flush interval that no test waits for.
const NEVER: Duration = Duration::from_secs(3600);

/// How a run of the graph ends.
#[derive(Clone, Copy, PartialEq)]
enum Run {
    Completes,
    Fails,
    /// The graph function does not end.
    Hangs,
}

/// How a test wants the graph.
#[derive(Clone)]
struct Setup {
    strategy: InputStrategy,
    criteria: ReactionMode,
    flush_interval: Duration,
    max_buffer_size: Option<usize>,
    run: Run,
    /// The value limit, in bytes. 0 is no limit.
    value_max_bytes: u64,
}

impl Setup {
    fn by_timer(strategy: InputStrategy) -> Self {
        Self {
            strategy,
            criteria: ReactionMode::WhenAny,
            flush_interval: Duration::from_millis(100),
            max_buffer_size: None,
            run: Run::Completes,
            value_max_bytes: 0,
        }
    }

    fn by_size(strategy: InputStrategy, size: usize) -> Self {
        Self {
            flush_interval: NEVER,
            max_buffer_size: Some(size),
            ..Self::by_timer(strategy)
        }
    }
}

/// One process: a runtime with the graph, and the batch of each fire.
struct Process {
    runtime: Option<tokio::runtime::Runtime>,
    parts: Option<(ComputationGraphScheduler, EndpointRegistry, DAL)>,
    fires: Arc<Mutex<Vec<Vec<u64>>>>,
}

/// Ends the process with no shutdown signal. The tasks stop first: the drop of
/// the scheduler is a shutdown signal for them.
impl Drop for Process {
    fn drop(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        let handle = runtime.handle().clone();
        runtime.shutdown_timeout(Duration::from_secs(2));
        // The pool of the database needs a runtime for its drop.
        let _guard = handle.enter();
        self.parts.take();
    }
}

impl Process {
    fn start(place: &Place, setup: Setup) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let fires = Arc::new(Mutex::new(Vec::new()));
        let recorded = fires.clone();
        let place = place.clone();
        let parts = runtime.block_on(async move {
            let dal = place.open().await;
            let registry = EndpointRegistry::new();
            let scheduler = ComputationGraphScheduler::with_dal(registry.clone(), dal.clone())
                .with_limits(cloacina::reactor::limits::ReactorLimits {
                    value_max_bytes: setup.value_max_bytes,
                    ..cloacina::reactor::limits::ReactorLimits::OFF
                });
            let run = setup.run;
            let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
                let recorded = recorded.clone();
                Box::pin(async move {
                    let batch = match cache.get::<Vec<u8>>("batch") {
                        Some(json) => serde_json::from_slice(&json.unwrap()).unwrap(),
                        None => Vec::new(),
                    };
                    recorded.lock().unwrap().push(batch);
                    match run {
                        Run::Completes => GraphResult::completed(vec![]),
                        Run::Fails => GraphResult::error(GraphError::Execution("no".to_string())),
                        Run::Hangs => std::future::pending().await,
                    }
                })
            });
            scheduler
                .load_graph(ComputationGraphDeclaration {
                    name: "batch_restart".to_string(),
                    accumulators: vec![
                        AccumulatorDeclaration {
                            name: "batch".to_string(),
                            factory: Arc::new(BatchAccumulatorFactory::new(
                                Some(setup.flush_interval),
                                setup.max_buffer_size,
                            )),
                        },
                        AccumulatorDeclaration {
                            name: "other".to_string(),
                            factory: Arc::new(PassthroughAccumulatorFactory),
                        },
                    ],
                    reactor: ReactorDeclaration {
                        criteria: setup.criteria,
                        strategy: setup.strategy,
                        graph_fn,
                        constructor: None,
                    },
                    tenant_id: None,
                    reactor_name: Some(REACTOR.to_string()),
                    topology: None,
                })
                .await
                .unwrap();
            (scheduler, registry, dal)
        });
        Self {
            runtime: Some(runtime),
            parts: Some(parts),
            fires,
        }
    }

    fn runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime.as_ref().unwrap()
    }

    fn parts(&self) -> &(ComputationGraphScheduler, EndpointRegistry, DAL) {
        self.parts.as_ref().unwrap()
    }

    fn push(&self, accumulator: &str, event: u64) {
        let bytes = serde_json::to_vec(&event).unwrap();
        let sent = self.parts().1.send_to_accumulator_waiting(
            accumulator,
            EndpointScope::untenanted(),
            bytes,
        );
        self.runtime().block_on(sent).unwrap();
    }

    fn fires(&self) -> Vec<Vec<u64>> {
        self.fires.lock().unwrap().clone()
    }

    /// The events in the stored buffer of the batch accumulator.
    fn stored(&self) -> Vec<u64> {
        let checkpoint = self.parts().2.checkpoint();
        let row = self
            .runtime()
            .block_on(checkpoint.load_checkpoint(REACTOR, "batch"))
            .unwrap();
        let events: Vec<Vec<u8>> = match row {
            Some(bytes) => cloacina::computation_graph::types::deserialize(&bytes).unwrap(),
            None => Vec::new(),
        };
        events
            .iter()
            .map(|e| serde_json::from_slice(e).unwrap())
            .collect()
    }

    fn until(&self, what: &str, ready: impl Fn(&Self) -> bool) {
        for _ in 0..200 {
            if ready(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!(
            "timed out: {what}. Fires {:?}, stored {:?}",
            self.fires(),
            self.stored()
        );
    }

    /// Waits long enough for several flushes and for a write of the state.
    fn settle(&self) {
        std::thread::sleep(Duration::from_millis(500));
    }

    /// Ends the process with no shutdown signal.
    fn kill(self) {
        drop(self);
    }

    /// Ends the process as an unload does.
    fn stop(self) {
        self.runtime().block_on(self.parts().0.shutdown_all());
    }
}

/// A batch that the graph ran does not run again after a kill or a stop.
fn a_run_batch_does_not_run_again(backend: Backend, setup: Setup) {
    for end in [Process::kill, Process::stop] {
        a_run_batch_does_not_run_again_after(backend, end, setup.clone());
    }
}

fn a_run_batch_does_not_run_again_after(backend: Backend, end: fn(Process), setup: Setup) {
    let store = Store::new(backend);
    let first = Process::start(&store.place, setup.clone());
    first.push("batch", 1);
    first.push("batch", 2);
    first.until("the events run", |p| p.fires().concat() == [1, 2]);
    first.settle();
    end(first);

    let second = Process::start(
        &store.place,
        Setup {
            flush_interval: Duration::from_millis(100),
            ..setup
        },
    );
    second.settle();
    second.push("batch", 3);
    second.until("the next event runs", |p| !p.fires().is_empty());
    second.settle();
    assert_eq!(second.fires().concat(), [3]);
    assert_eq!(second.stored(), Vec::<u64>::new());
    second.kill();
}

fn a_batch_that_the_timer_flushed_does_not_run_again(backend: Backend) {
    a_run_batch_does_not_run_again(backend, Setup::by_timer(InputStrategy::Sequential));
    a_run_batch_does_not_run_again(backend, Setup::by_timer(InputStrategy::Latest));
}

/// The same for a batch whose run failed.
fn a_batch_whose_run_failed_does_not_run_again(backend: Backend) {
    for strategy in [InputStrategy::Sequential, InputStrategy::Latest] {
        a_run_batch_does_not_run_again(
            backend,
            Setup {
                run: Run::Fails,
                ..Setup::by_timer(strategy)
            },
        );
    }
}

fn a_batch_that_the_size_flushed_does_not_run_again(backend: Backend) {
    a_run_batch_does_not_run_again(backend, Setup::by_size(InputStrategy::Sequential, 2));
    a_run_batch_does_not_run_again(backend, Setup::by_size(InputStrategy::Latest, 2));
}

/// The events in the buffer at a stop run one time, before or after it.
fn the_buffer_at_a_stop_runs_one_time(backend: Backend) {
    for strategy in [InputStrategy::Sequential, InputStrategy::Latest] {
        let store = Store::new(backend);
        let mut setup = Setup::by_size(strategy, 100);
        let first = Process::start(&store.place, setup.clone());
        first.push("batch", 1);
        first.push("batch", 2);
        first.until("the buffer is stored", |p| p.stored() == [1, 2]);
        let fires = first.fires.clone();
        first.stop();
        let mut all = fires.lock().unwrap().concat();

        setup.flush_interval = Duration::from_millis(100);
        let second = Process::start(&store.place, setup);
        second.settle();
        second.push("batch", 3);
        second.until("the next event runs", |p| p.fires().concat().contains(&3));
        second.settle();
        all.extend(second.fires().concat());
        assert_eq!(all, [1, 2, 3]);
        second.kill();
    }
}

/// A kill in the middle of a run: the batch runs again after the restart, with
/// no new event.
fn a_batch_runs_again_after_a_kill_in_its_run(backend: Backend) {
    for strategy in [InputStrategy::Sequential, InputStrategy::Latest] {
        let store = Store::new(backend);
        let mut setup = Setup::by_timer(strategy);
        setup.run = Run::Hangs;
        let first = Process::start(&store.place, setup.clone());
        first.push("batch", 1);
        first.until("the run starts", |p| !p.fires().is_empty());
        first.settle();
        first.kill();

        setup.run = Run::Completes;
        let second = Process::start(&store.place, setup);
        second.until("the batch runs again", |p| p.fires().concat().contains(&1));
        second.kill();
    }
}

/// A kill while the batch waits in the reactor: the reactor has a batch and
/// needs one more source. The batch is there after the restart.
fn a_batch_that_waits_for_one_more_source_survives_a_kill(backend: Backend) {
    for strategy in [InputStrategy::Sequential, InputStrategy::Latest] {
        let store = Store::new(backend);
        let mut setup = Setup::by_timer(strategy);
        setup.criteria = ReactionMode::WhenAll;
        let first = Process::start(&store.place, setup.clone());
        first.push("batch", 1);
        first.settle();
        assert!(first.fires().is_empty());
        first.kill();

        let second = Process::start(&store.place, setup);
        second.settle();
        second.push("other", 9);
        second.until("the graph runs on both sources", |p| !p.fires().is_empty());
        second.settle();
        assert_eq!(second.fires().concat(), [1]);
        second.kill();
    }
}

/// A batch over the value limit cannot go to the reactor. It leaves the stored
/// buffer, so it does not come back at each start.
fn a_batch_that_cannot_go_leaves_the_stored_buffer(backend: Backend) {
    let store = Store::new(backend);
    let mut setup = Setup::by_size(InputStrategy::Sequential, 3);
    setup.value_max_bytes = 20;
    let process = Process::start(&store.place, setup);
    for event in [1_000_001, 1_000_002, 1_000_003] {
        process.push("batch", event);
    }
    process.settle();
    assert!(process.fires().is_empty());
    assert_eq!(process.stored(), Vec::<u64>::new());
    process.kill();
}

on_each_backend!(
    a_batch_that_the_timer_flushed_does_not_run_again,
    a_batch_whose_run_failed_does_not_run_again,
    a_batch_that_the_size_flushed_does_not_run_again,
    the_buffer_at_a_stop_runs_one_time,
    a_batch_runs_again_after_a_kill_in_its_run,
    a_batch_that_waits_for_one_more_source_survives_a_kill,
    a_batch_that_cannot_go_leaves_the_stored_buffer,
);
