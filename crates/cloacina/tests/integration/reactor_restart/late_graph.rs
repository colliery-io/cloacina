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

//! CLOACINA-T-1796: the stored events of a reactor wait for the graphs of other
//! packages. After a restart, those graphs bind some time after the reactor
//! starts. Each process is a tokio runtime. A kill drops the runtime with no
//! shutdown signal.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cloacina_computation_graph::{GraphResult, InputCache};

use cloacina::computation_graph::packaging_bridge::BatchAccumulatorFactory;
use cloacina::computation_graph::scheduler::{
    AccumulatorDeclaration, ComputationGraphDeclaration, ComputationGraphScheduler,
    ReactorDeclaration,
};
use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
use cloacina::reactor::start_hold::LoadHold;
use cloacina::reactor::{CompiledGraphFn, InputStrategy, ReactionMode};

use super::{Backend, Place, Store, on_each_backend};

const REACTOR: &str = "late_graph_rx";
/// The time between the start of the reactor and the bind of a late graph.
const LATE: Duration = Duration::from_secs(2);

/// How a run of a graph ends.
#[derive(Clone, Copy)]
enum Run {
    Completes,
    /// The graph function does not end.
    Hangs,
}

/// The events that each graph ran on, by graph name.
type Runs = Arc<Mutex<HashMap<String, Vec<u64>>>>;

/// One process: a runtime with the reactor.
struct Process {
    runtime: Option<tokio::runtime::Runtime>,
    parts: Option<(ComputationGraphScheduler, EndpointRegistry)>,
    runs: Runs,
    hold: Mutex<Option<LoadHold>>,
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
    /// Starts a process that loads the package of the reactor only.
    fn start(place: &Place, strategy: InputStrategy) -> Self {
        Self::start_with(place, strategy, |_| None)
    }

    /// [`Self::start`] with a hold that the process takes before the load.
    fn start_with(
        place: &Place,
        strategy: InputStrategy,
        hold: impl FnOnce(&ComputationGraphScheduler) -> Option<LoadHold>,
    ) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let place = place.clone();
        let (parts, hold) = runtime.block_on(async move {
            let dal = place.open().await;
            let registry = EndpointRegistry::new();
            let scheduler = ComputationGraphScheduler::with_dal(registry.clone(), dal);
            let hold = hold(&scheduler);
            scheduler
                .load_reactor(
                    REACTOR.to_string(),
                    vec![AccumulatorDeclaration {
                        name: "in".to_string(),
                        // It asks the reactor to store each event.
                        factory: Arc::new(BatchAccumulatorFactory::new(None, Some(1))),
                    }],
                    ReactionMode::WhenAny,
                    strategy,
                    None,
                    vec![],
                    None,
                )
                .await
                .unwrap();
            ((scheduler, registry), hold)
        });
        Self {
            runtime: Some(runtime),
            parts: Some(parts),
            runs: Runs::default(),
            hold: Mutex::new(hold),
        }
    }

    fn block_on<T>(&self, work: impl Future<Output = T>) -> T {
        self.runtime.as_ref().unwrap().block_on(work)
    }

    fn scheduler(&self) -> &ComputationGraphScheduler {
        &self.parts.as_ref().unwrap().0
    }

    /// Loads the package of a graph that names the reactor.
    fn load_graph(&self, name: &str, run: Run) {
        let runs = self.runs.clone();
        let graph = name.to_string();
        let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
            let (runs, graph) = (runs.clone(), graph.clone());
            Box::pin(async move {
                let json = cache.get::<Vec<u8>>("in").unwrap().unwrap();
                let batch: Vec<u64> = serde_json::from_slice(&json).unwrap();
                runs.lock().unwrap().entry(graph).or_default().extend(batch);
                match run {
                    Run::Completes => GraphResult::completed(vec![]),
                    Run::Hangs => std::future::pending().await,
                }
            })
        });
        self.block_on(self.scheduler().load_graph(ComputationGraphDeclaration {
            name: name.to_string(),
            accumulators: vec![],
            reactor: ReactorDeclaration {
                criteria: ReactionMode::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: None,
            reactor_name: Some(REACTOR.to_string()),
            topology: None,
        }))
        .unwrap();
    }

    /// Drops the hold of the load.
    fn end_load(&self) {
        self.hold.lock().unwrap().take();
    }

    /// The fires of the reactor in this process, with a graph or with none.
    fn fire_count(&self) -> u64 {
        let registry = &self.parts.as_ref().unwrap().1;
        let handle = self
            .block_on(registry.get_reactor_handle(REACTOR, EndpointScope::untenanted()))
            .unwrap();
        handle.stats().0
    }

    fn push(&self, event: u64) {
        let bytes = serde_json::to_vec(&event).unwrap();
        let registry = &self.parts.as_ref().unwrap().1;
        self.block_on(registry.send_to_accumulator_waiting(
            "in",
            EndpointScope::untenanted(),
            bytes,
        ))
        .unwrap();
    }

    fn runs(&self, graph: &str) -> Vec<u64> {
        let runs = self.runs.lock().unwrap();
        runs.get(graph).cloned().unwrap_or_default()
    }

    fn until(&self, what: &str, ready: impl Fn(&Self) -> bool) {
        for _ in 0..200 {
            if ready(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out: {what}. Runs {:?}", self.runs.lock().unwrap());
    }

    /// Waits for a write of the state.
    fn settle(&self) {
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Stores the events 1, 2 and 3 as not run: a process that dies while
/// `graphs` run on event 1.
fn store_three_events(store: &Store, strategy: InputStrategy, graphs: &[&str]) {
    let first = Process::start(&store.place, strategy);
    for graph in graphs {
        first.load_graph(graph, Run::Hangs);
    }
    first.push(1);
    first.until("the run starts", |p| {
        graphs.iter().all(|g| !p.runs(g).is_empty())
    });
    first.push(2);
    first.push(3);
    first.settle();
}

/// The graph of another package gets each stored event.
fn a_late_graph_runs_on_each_stored_event(backend: Backend) {
    let store = Store::new(backend);
    store_three_events(&store, InputStrategy::Sequential, &["late"]);

    let second = Process::start(&store.place, InputStrategy::Sequential);
    std::thread::sleep(LATE);
    second.load_graph("late", Run::Completes);
    second.until("the stored events run", |p| p.runs("late").len() >= 3);
    second.settle();
    assert_eq!(second.runs("late"), [1, 2, 3]);
}

/// A `latest` reactor fires the late graph with its stored values.
fn a_late_graph_runs_on_the_stored_values(backend: Backend) {
    let store = Store::new(backend);
    store_three_events(&store, InputStrategy::Latest, &["late"]);

    let second = Process::start(&store.place, InputStrategy::Latest);
    std::thread::sleep(LATE);
    second.load_graph("late", Run::Completes);
    second.until("the stored values run", |p| !p.runs("late").is_empty());
}

/// With a hold, each graph of a pass gets the stored events: the first bind
/// does not start the reactor.
fn each_graph_of_a_load_runs_on_each_stored_event(backend: Backend) {
    let store = Store::new(backend);
    store_three_events(&store, InputStrategy::Sequential, &["early", "late"]);

    let second = Process::start_with(&store.place, InputStrategy::Sequential, |s| {
        Some(s.hold_first_fires(None))
    });
    second.load_graph("early", Run::Completes);
    // More events than the reactor has room for in its signal channel.
    for event in 4..=100 {
        second.push(event);
    }
    std::thread::sleep(LATE);
    second.load_graph("late", Run::Completes);
    assert_eq!(second.runs("early"), Vec::<u64>::new());
    second.end_load();
    second.until("the events run", |p| p.runs("late").len() >= 100);
    second.settle();
    let all: Vec<u64> = (1..=100).collect();
    assert_eq!(second.runs("early"), all);
    assert_eq!(second.runs("late"), all);
}

/// A process that ends in the wait keeps the stored events, and the ones that
/// came in during the wait.
fn an_end_in_the_wait_keeps_the_events(backend: Backend) {
    for stops in [true, false] {
        let store = Store::new(backend);
        store_three_events(&store, InputStrategy::Sequential, &["late"]);

        let second = Process::start(&store.place, InputStrategy::Sequential);
        if stops {
            second.push(4);
            second.settle();
            second.block_on(second.scheduler().shutdown_all());
        }
        drop(second);

        let third = Process::start(&store.place, InputStrategy::Sequential);
        third.load_graph("late", Run::Completes);
        let all = if stops {
            vec![1, 2, 3, 4]
        } else {
            vec![1, 2, 3]
        };
        third.until("the events run", |p| p.runs("late").len() >= all.len());
        third.settle();
        assert_eq!(third.runs("late"), all);
    }
}

/// A graph that does not come back does not hold the reactor: it runs its
/// stored events after the limit, and the next graph gets the new events only.
fn a_removed_graph_does_not_hold_the_reactor(backend: Backend) {
    let store = Store::new(backend);
    store_three_events(&store, InputStrategy::Sequential, &["removed"]);

    let second = Process::start(&store.place, InputStrategy::Sequential);
    assert_eq!(second.fire_count(), 0);
    for _ in 0..60 {
        if second.fire_count() == 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert_eq!(second.fire_count(), 3);
    second.load_graph("new", Run::Completes);
    second.push(4);
    second.until("the new event runs", |p| !p.runs("new").is_empty());
    second.settle();
    assert_eq!(second.runs("new"), [4]);
}

on_each_backend!(
    a_late_graph_runs_on_each_stored_event,
    a_late_graph_runs_on_the_stored_values,
    each_graph_of_a_load_runs_on_each_stored_event,
    an_end_in_the_wait_keeps_the_events,
    a_removed_graph_does_not_hold_the_reactor,
);
