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

//! The computation graph scheduler: it starts, supervises and stops the
//! accumulator and reactor tasks of computation graph declarations.
//!
//! It is the partner of the Unified Scheduler for computation graphs. It gets
//! declarations from the reconciler and connects their channels. It starts
//! tokio tasks, adds endpoints to the registry, and restarts a task that
//! panics.

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{RwLock, mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::accumulator::{AccumulatorHealth, health_channel, shutdown_signal};
use crate::computation_graph::types::{GraphResult, InputCache, SourceName};
use crate::reactor::endpoints::{AccumulatorAuthPolicy, EndpointRegistry, ReactorAuthPolicy};
use crate::reactor::runtime::{
    CompiledGraphFn, InputStrategy, ReactionMode, ReactorFireDecider, ReactorHandle,
    ReactorRuntime, reactor_health_channel,
};
use crate::tenant_scope::{TenantKey, TenantScope, resolve_tenant_key};

/// The declaration of a computation graph, for the
/// [`ComputationGraphScheduler`] to load.
#[derive(Clone)]
pub struct ComputationGraphDeclaration {
    /// The unique name of this computation graph.
    pub name: String,
    /// The accumulator declarations.
    pub accumulators: Vec<AccumulatorDeclaration>,
    /// The reactor declaration.
    pub reactor: ReactorDeclaration,
    /// The tenant that owns this graph. `None` means global.
    pub tenant_id: Option<String>,
    /// The explicit reactor name. With `Some(name)`, all graph declarations
    /// that name the same reactor share one reactor instance. A second
    /// `load_graph` call with the same contract does not start the reactor
    /// again. It only binds the new graph as one more subscriber. With `None`
    /// (the default of the bundled form), the scheduler makes a reactor name
    /// for the graph (`__Reactor_<graph_name>`). So each graph has its own
    /// reactor, as callers expect.
    pub reactor_name: Option<String>,
    /// The node and edge topology of this graph, as JSON, from the FFI
    /// metadata of the package. The health API shows it as the DAG of the
    /// graph. `None` for packages from before the topology.
    pub topology: Option<String>,
}

/// The declaration of one accumulator.
#[derive(Clone)]
pub struct AccumulatorDeclaration {
    /// The accumulator name, which is also its WebSocket endpoint name.
    pub name: String,
    /// The factory that makes the accumulator instance.
    pub factory: Arc<dyn AccumulatorFactory>,
}

/// The configuration that [`AccumulatorFactory::spawn`] gets: the store, the
/// health and the limits of the accumulator.
pub struct AccumulatorSpawnConfig {
    /// Where the accumulator keeps its checkpoints: the database, or the
    /// memory store of a graph runner. `None` in embedded use and in tests.
    pub dal: Option<crate::reactor::state_store::StateHandle>,
    /// The sender of the health state. `None` when nothing reads the health.
    pub health_tx: Option<watch::Sender<AccumulatorHealth>>,
    /// The graph name: the key of the checkpoints in the store.
    pub graph_name: String,
    /// The shared freshness probe of the `BoundarySender` of the accumulator.
    /// The factory builds the sender with `BoundarySender::with_freshness`. So
    /// the registry can report `events_total` and the last event of this
    /// source.
    pub freshness: crate::accumulator::FreshnessHandle,
    /// The value limit of the accumulator (CLOACINA-T-1327), for
    /// `BoundarySender::with_value_limit`. 0 means no limit.
    pub value_max_bytes: u64,
}

/// The factory that makes accumulator instances.
///
/// Rust cannot clone a trait object, so a factory makes a new one each time.
pub trait AccumulatorFactory: Send + Sync {
    /// Makes a new accumulator instance and starts its runtime.
    ///
    /// Gives:
    /// - The sender of the socket channel of the accumulator.
    /// - The handle of the spawned task.
    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>);

    /// The declared commit mode of the stream source of the accumulator
    /// (CLOACINA-T-1381). It is the config key `commit` of a provider stream
    /// source, for example `after_stored` or `auto`. `None` when the
    /// accumulator has no such source, or its config names no mode. The
    /// source then has its default, `after_stored`.
    fn commit_mode(&self) -> Option<String> {
        None
    }
}

/// The commit mode of a stream source that commits by itself, with no word
/// from the host (CLOACINA-T-1381).
pub(crate) const COMMIT_MODE_AUTO: &str = "auto";

/// Why a graph runner refuses the accumulator `name`, whose stream source
/// declares `commit = "auto"` (CLOACINA-T-1381).
pub(crate) fn auto_commit_refusal(name: &str) -> String {
    format!(
        "accumulator '{name}': `commit = \"auto\"` is refused for a reactor on an agent. \
         With `auto` the source commits an offset before a stored checkpoint covers its \
         event, so a restart or a failover loses the event (the no-loss rule of \
         CLOACINA-A-0024). Use `commit = \"after_stored\"` (the default). `auto` is for a \
         reactor in embedded use or on a server with `--single-trust`"
    )
}

/// The declaration of the reactor.
#[derive(Clone)]
pub struct ReactorDeclaration {
    /// The reaction criteria (`when_any` or `when_all`).
    ///
    /// The reactor does not read them when `constructor` is `Some(..)`. Then
    /// the WASM `evaluate` of a reactor constructor replaces the criteria over
    /// the dirty flags.
    pub criteria: ReactionMode,
    /// The input strategy (`latest` or `sequential`).
    pub strategy: InputStrategy,
    /// The compiled graph function.
    pub graph_fn: CompiledGraphFn,
    /// An optional reference to a packaged WASM reactor constructor.
    ///
    /// With `Some(..)`, the WASM `evaluate` of the named constructor decides
    /// each fire of the reactor.
    /// [`load_reactor`](ComputationGraphScheduler::load_reactor) resolves it on
    /// the provider search path, and sets it with
    /// [`ReactorRuntime::with_evaluator`], in place of `criteria`. `None` (the default)
    /// is the native reactor, with criteria over the dirty flags.
    pub constructor: Option<cloacina_computation_graph::ReactorConstructorRef>,
}

/// The status of a computation graph that the scheduler runs.
#[derive(Debug, Clone)]
pub struct GraphStatus {
    pub name: String,
    pub accumulators: Vec<String>,
    pub paused: bool,
    pub running: bool,
    /// The health state of the reactor. `None` when nothing tracks the
    /// health.
    pub health: Option<crate::reactor::runtime::ReactorHealth>,
    /// The tenant scope of the graph at load. `None` for a graph with one
    /// tenant, or of the admin. The health endpoints of each tenant use it to
    /// filter by the authorization of the caller.
    pub tenant_id: Option<String>,
    /// The node and edge topology of this graph, as JSON, for the health API
    /// to show the DAG of the graph. `None` for graphs from before the
    /// topology.
    pub topology: Option<String>,
    /// The name of the reactor of this graph: the trigger that fires it.
    /// `None` only when the scheduler has no record of the reactor.
    pub reactor: Option<String>,
    /// The reaction mode of the reactor of the graph: `"when_any"` or
    /// `"when_all"`.
    pub reaction_mode: String,
    /// The input strategy of the reactor of the graph: `"latest"` or
    /// `"sequential"`.
    pub input_strategy: String,
    /// The total of fires since the load (the live counter of the reactor).
    pub fires: u64,
    /// The Unix time in milliseconds of the last fire, or `None` before the
    /// first fire.
    pub last_fire_unix_ms: Option<i64>,
}

/// The status of a reactor that the scheduler runs. A reactor is a unit of
/// its own. It loads (`load_reactor`), and graphs bind to it after that
/// (`bind_graph_to_reactor`). So a reactor can run with **no graph**.
/// `list_graphs` starts from the graphs and leaves out such a reactor. This
/// status starts from the reactors, from the `reactors` map.
#[derive(Debug, Clone)]
pub struct ReactorStatus {
    /// The reactor name (the key of the `reactors` map).
    pub name: String,
    /// The accumulators of this reactor, in the order of the declaration.
    pub accumulators: Vec<String>,
    /// The firing criteria: `"when_any"` or `"when_all"`.
    pub reaction_mode: String,
    /// The input strategy: `"latest"` or `"sequential"`.
    pub input_strategy: String,
    /// The graphs that this reactor fires (empty when the reactor has no graph
    /// yet).
    pub bound_graphs: Vec<String>,
    pub paused: bool,
    pub running: bool,
    /// The health state of the reactor. `None` when nothing tracks the
    /// health.
    pub health: Option<crate::reactor::runtime::ReactorHealth>,
    /// The tenant scope at load. `None` for a reactor with one tenant, or of
    /// the admin.
    pub tenant_id: Option<String>,
    /// The total of fires since the load (the live counter of the reactor).
    pub fires: u64,
    /// The Unix time in milliseconds of the last fire, or `None` before the
    /// first fire.
    pub last_fire_unix_ms: Option<i64>,
}

/// Checks that two declarations with the same reactor name agree on the
/// contract of the reactor. A difference is an error for the operator, not a
/// silent no-op. The second package can have different accumulators or
/// firing criteria. A bind to the reactor that runs would drop them with no
/// sign.
fn check_reactor_contract_matches(
    existing: &ComputationGraphDeclaration,
    new: &ComputationGraphDeclaration,
) -> Result<(), String> {
    let existing_accs: Vec<&str> = existing
        .accumulators
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    let new_accs: Vec<&str> = new.accumulators.iter().map(|a| a.name.as_str()).collect();
    if existing_accs != new_accs {
        return Err(format!(
            "accumulator set differs (existing: {:?}, new: {:?})",
            existing_accs, new_accs
        ));
    }
    if existing.reactor.criteria != new.reactor.criteria {
        return Err("reaction criteria differ".to_string());
    }
    if existing.reactor.strategy != new.reactor.strategy {
        return Err("input strategy differs".to_string());
    }
    if existing.tenant_id != new.tenant_id {
        return Err(format!(
            "tenant ownership differs (existing: {:?}, new: {:?})",
            existing.tenant_id, new.tenant_id
        ));
    }
    Ok(())
}

/// A stand-in `CompiledGraphFn` for the made-up declaration that holds a
/// reactor in `RunningGraph.declaration`. Nothing calls it: the dispatcher of
/// the reactor reads the subscribers map.
fn dummy_graph_fn() -> CompiledGraphFn {
    Arc::new(|_cache: InputCache| Box::pin(async move { GraphResult::completed(vec![]) }))
}

/// Resolves a [`cloacina_computation_graph::ReactorConstructorRef`] into a
/// live firing decider.
///
/// A `None` reference gives a `None` decider: the native reactor with criteria
/// over the dirty flags. `Some(ref)` loads the named WASM reactor constructor
/// through the provider seam. It resolves `from` on the provider search path,
/// binds `config` BY NAME, and checks the resolved `constructor` name. It
/// gives the result as an `Arc<dyn ReactorFireDecider>` for
/// [`ReactorRuntime::with_evaluator`]. The load blocks (it builds a `PluginHost`, and
/// loads and configures the wasmtime component), so it runs on
/// `spawn_blocking`.
///
/// The `constructors-wasm` feature is off by default. A build without the
/// feature fails on a reference with a clear error. It does not ignore the
/// firing logic of the author.
///
/// `provider_root` is the tree where the reconciler put the providers of the
/// package. `None` falls back to the ambient
/// [`crate::registry::loader::provider_search_path`], for embedded use and
/// tests. A host with many tenants MUST give `Some(..)`. This resolution runs
/// on a `spawn_blocking` thread. So an ambient read can see what the load of
/// another tenant at the same time left.
async fn resolve_reactor_evaluator(
    constructor: &Option<cloacina_computation_graph::ReactorConstructorRef>,
    provider_root: Option<std::path::PathBuf>,
) -> Result<Option<Arc<dyn ReactorFireDecider>>, String> {
    let Some(cref) = constructor else {
        return Ok(None);
    };
    let _ = &provider_root;

    #[cfg(feature = "constructors-wasm")]
    {
        let cref = cref.clone();
        let search_path =
            provider_root.unwrap_or_else(crate::registry::loader::provider_search_path);
        let decider = tokio::task::spawn_blocking(move || {
            let grants = crate::registry::loader::grants::GrantSpec::from_pairs(cref.grants);
            // CLOACINA-T-0920: re-parse the author's `runtime = ".."` pin fail-closed
            // (the ref carries it as a String to keep the CG crate contract-free).
            let pin = cref
                .runtime
                .as_deref()
                .map(|lit| {
                    crate::registry::loader::parse_runtime_pin(
                        &format!("reactor constructor '{}'", cref.constructor),
                        lit,
                    )
                })
                .transpose()?;
            crate::registry::loader::constructor_loader::load_reactor_constructor_node_pinned_in(
                &search_path,
                &cref.from,
                &cref.constructor,
                cref.config,
                grants,
                pin,
            )
        })
        .await
        .map_err(|e| format!("reactor constructor load task join failed: {e}"))?
        .map_err(|e| format!("reactor constructor load failed: {e}"))?;
        Ok(Some(decider))
    }

    #[cfg(not(feature = "constructors-wasm"))]
    {
        Err(format!(
            "reactor declares constructor '{}' from provider '{}', but this build lacks \
             the 'constructors-wasm' feature required to load WASM reactor constructors",
            cref.constructor, cref.from
        ))
    }
}

/// The subscribers of one reactor instance, by graph name.
///
/// A reactor can have no subscriber, one, or many. All graph declarations
/// that name the same reactor share one instance, also across packages.
type ReactorSubscribers = Arc<RwLock<HashMap<String, CompiledGraphFn>>>;

/// Builds the dispatcher [`CompiledGraphFn`] that [`ReactorRuntime::new`] gets.
///
/// On a fire, it reads the current subscriber map and runs all subscribers
/// at the same time, with `futures::future::join_all`. A slow subscriber does
/// not stop a fast one. The dispatcher logs the error of a subscriber, and
/// the others go on. The reactor sees one `GraphResult::Completed` for each
/// fire, whatever the count of subscribers. So the fire counter counts the
/// fires of the reactor.
fn make_subscriber_dispatcher(
    reactor_name: String,
    subscribers: ReactorSubscribers,
) -> CompiledGraphFn {
    Arc::new(move |cache: InputCache| {
        let reactor_name = reactor_name.clone();
        let subscribers = subscribers.clone();
        Box::pin(async move {
            let snapshot: Vec<(String, CompiledGraphFn)> = subscribers
                .read()
                .await
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();

            // Pass 1: kick off all subscriber invocations concurrently.
            let futures = snapshot.into_iter().map(|(graph_name, graph_fn)| {
                let cache = cache.clone();
                async move {
                    let result = graph_fn(cache).await;
                    (graph_name, result)
                }
            });
            let results = futures::future::join_all(futures).await;

            // Pass 2: log per-subscriber errors + aggregate their terminal
            // outputs (CLOACINA-T-0775) so the reactor records per-fire outputs.
            // No short-circuit; the reactor treats this as one firing regardless
            // of how many subscribers succeeded.
            let mut outputs_json: Vec<serde_json::Value> = Vec::new();
            for (graph_name, result) in results {
                match result {
                    GraphResult::Error(e) => {
                        tracing::error!(
                            reactor = %reactor_name,
                            graph = %graph_name,
                            "subscriber graph failed: {}",
                            e
                        );
                    }
                    GraphResult::Completed {
                        outputs_json: oj, ..
                    } => outputs_json.extend(oj),
                }
            }
            GraphResult::completed_with_json(vec![], outputs_json)
        })
    })
}

/// A reactor load whose ownership claim failed, kept as it was, so a
/// takeover can finish it later. Each field is what
/// [`ComputationGraphScheduler::load_reactor_in`] got. `pending_binds` collects
/// the graph binds that `load_graph` skipped because another replica owned
/// the reactor. A takeover must replay those too. Else the reactor starts
/// with no subscribers and fires into nothing.
struct PendingForeignLoad {
    reactor_name: String,
    accumulators: Vec<AccumulatorDeclaration>,
    criteria: ReactionMode,
    strategy: InputStrategy,
    tenant_id: Option<String>,
    register_aliases: Vec<String>,
    constructor: Option<cloacina_computation_graph::ReactorConstructorRef>,
    provider_root: Option<std::path::PathBuf>,
    pending_binds: Vec<(String, CompiledGraphFn)>,
    /// CLOACINA-T-1189: the accumulators that the criteria read. Empty means
    /// all.
    criteria_sources: Vec<String>,
}

/// The state of a running reactor and the computation graphs that it fires.
struct RunningGraph {
    /// The sender of the shutdown signal.
    shutdown_tx: watch::Sender<bool>,
    /// The receiver of the shutdown signal. A clone of it starts an
    /// accumulator again.
    shutdown_rx: watch::Receiver<bool>,
    /// The sender of the boundary channel. All accumulators share it, also
    /// after a restart.
    boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
    /// The task handles of the accumulators.
    accumulator_handles: Vec<(String, JoinHandle<()>)>,
    /// The task handle of the reactor.
    reactor_handle: JoinHandle<()>,
    /// The reactor handle, for pause, resume and queries.
    reactor_shared: ReactorHandle,
    /// The health receiver of the reactor, for the status.
    reactor_health_rx: Option<watch::Receiver<crate::reactor::runtime::ReactorHealth>>,
    /// The declaration, for restarts.
    declaration: ComputationGraphDeclaration,
    /// The owner in the endpoint registry of each accumulator and reactor of
    /// this graph. The running graph keeps it, so a restart or an unload adds
    /// or removes the same `(tenant, name)` keys that the load claimed.
    owner: crate::reactor::endpoints::EndpointOwner,
    /// The subscribers of this reactor: one or many graphs.
    subscribers: ReactorSubscribers,
    /// The endpoint registry keys of this reactor. They always include the
    /// name of the reactor. Callers through `load_graph` also add the name of
    /// the first graph as an alias, so that
    /// `cloacinactl reactor force-fire <graph>` still works. An unload removes
    /// all keys, and a restart adds them again.
    endpoint_registry_keys: Vec<String>,
    /// The count of failures in a row of each component.
    failure_counts: HashMap<String, u32>,
    /// The time of the last successful operation of each component, to set the
    /// failure count back to zero.
    last_success: HashMap<String, std::time::Instant>,
    /// The firing decider of the reactor constructor. `Some(..)` when this
    /// reactor loaded with a [`ReactorConstructorRef`]. The scheduler resolved
    /// the WASM `evaluate` ONCE at the load and shares it (it is
    /// `Send + Sync`). So the supervisor uses it again on a restart, and does
    /// not load the component again. `None` is the native reactor, with
    /// criteria over the dirty flags.
    evaluator: Option<Arc<dyn ReactorFireDecider>>,
    /// CLOACINA-T-1189: the accumulators the criteria read, kept for a
    /// restart. Empty: every accumulator.
    criteria_sources: Vec<SourceName>,
}

/// The most failures in a row before the scheduler stops a component for
/// good.
const MAX_RECOVERY_ATTEMPTS: u32 = 5;

/// All the values of the `state` label of `cloacina_component_health`. On
/// each tick, the supervisor sets each other value to zero. So exactly one
/// state is `1` for each (graph, component). Keep this list the same as the
/// metric docs.
const COMPONENT_HEALTH_STATES: &[&str] = &["healthy", "degraded", "starting", "stopped", "crashed"];

/// Sets the `cloacina_component_health` gauge of one component: `current` to
/// `1.0`, and each other label value of [`COMPONENT_HEALTH_STATES`] to `0.0`.
/// With one function for it, the rule "exactly one state for each
/// (graph, component)" holds when new callers come.
fn emit_component_health(graph: &str, component: &str, current: &'static str) {
    for state in COMPONENT_HEALTH_STATES {
        let value = if *state == current { 1.0 } else { 0.0 };
        metrics::gauge!(
            "cloacina_component_health",
            "graph" => graph.to_string(),
            "component" => component.to_string(),
            "state" => *state,
        )
        .set(value);
    }
}

/// Sorts the result of a finished [`JoinHandle`] into a value of the `reason`
/// label of `cloacina_supervisor_restarts_total`.
///
/// The supervisor can see only `panic` and `error`. The value
/// `shutdown_timeout` is also in the metric docs, but no code of this crate
/// records it.
fn classify_join_result(result: Result<(), tokio::task::JoinError>) -> &'static str {
    match result {
        Ok(_) => "error",
        Err(e) if e.is_panic() => "panic",
        Err(_) => "error",
    }
}

/// The base delay of the exponential backoff. It doubles on each failure, up
/// to 60 s.
const BACKOFF_BASE_SECS: u64 = 1;

/// The longest backoff delay.
const BACKOFF_MAX_SECS: u64 = 60;

/// How long a component must work before its failure count goes back to
/// zero.
const SUCCESS_RESET_SECS: u64 = 60;

/// How often the supervision loop looks for crashed reactors and
/// accumulators (CLOACINA-T-1227). The server and `DefaultRunner` both use
/// it.
pub const SUPERVISION_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// The running supervision loop of a scheduler (CLOACINA-T-1227).
struct SupervisionLoop {
    stop: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

/// A restart that phase 1 of
/// [`ComputationGraphScheduler::check_and_restart_failed`] decides, under the
/// write lock of the reactors. The scheduler does it after it releases the
/// lock. The backoff sleep and the write of the recovery event must never
/// occur while the scheduler holds the lock. Else each list or health reader
/// waits behind them, for up to [`BACKOFF_MAX_SECS`], in a storm of
/// restarts.
enum PlannedRestart {
    /// The reactor task ended: a restart of the full graph (new channels, and
    /// a new start of the accumulators and the reactor).
    Reactor {
        /// The full `(tenant, name)` key of the reactor to restart.
        reactor_key: TenantKey,
        /// `"{reactor}::reactor"`: the component key of the recovery event.
        component_key: String,
        /// The failure count when the scheduler found the crash. The recovery
        /// event uses it.
        attempt: u32,
        backoff_secs: u64,
        /// The finished handle, taken in phase 1. So phase 2 can tell a panic
        /// from an error with no lock.
        dead: JoinHandle<()>,
    },
    /// An accumulator task ended: a new start of that accumulator only.
    Accumulator {
        reactor_key: TenantKey,
        acc_name: String,
        component_key: String,
        attempt: u32,
        backoff_secs: u64,
        dead: JoinHandle<()>,
    },
}

/// The computation graph scheduler. It loads reactors and computation graphs,
/// supervises them, and sends operator commands to the running instances.
pub struct ComputationGraphScheduler {
    /// The endpoint registry, for WebSocket routing.
    registry: EndpointRegistry,
    /// The running reactors, by `(tenant, reactor name)`. Each reactor owns a
    /// subscriber map, which can hold one or more graphs that share this
    /// reactor instance.
    ///
    /// ONE scheduler `Arc` serves all tenants. The `TenantRunnerCache` of
    /// `cloacina-server` sets the same instance on the runner of each tenant.
    /// So the tenant must be in the key. With the name alone, the reactors of
    /// two tenants with the same name collide in the process.
    /// `tenant_id: None` is the entry for embedded use, with no tenant.
    reactors: Arc<RwLock<HashMap<TenantKey, RunningGraph>>>,
    /// The owner of each reactor among the replicas (CLOACINA-A-0012).
    ///
    /// `None` is the default, and the ONLY value for embedded use and SQLite.
    /// With `None`, each code path below behaves as it did before this
    /// feature. CLOACINA-A-0012 requires those deployments to stay the same,
    /// byte for byte. The sure way is that they run none of this code.
    ownership: Option<Arc<dyn crate::reactor::ownership::ReactorOwnership>>,
    /// The reactors that this replica loaded but does NOT own. Another replica
    /// won the claim, so nothing runs here for them.
    ///
    /// This is not the same as "not loaded": the package IS here, but this
    /// replica does not run the reactor. Callers need the difference. A bind
    /// of a graph to a reactor that another replica owns must do nothing,
    /// with no error. It must not give the error "reactor not loaded".
    ///
    /// Inject routing reads it too, through
    /// [`Self::foreign_reactor_for_accumulator`].
    foreign_reactors: Arc<RwLock<std::collections::HashSet<TenantKey>>>,
    /// All that the scheduler needs to FINISH a load whose claim failed. So
    /// the watchdog tick can try a takeover when the owner dies. Without it, a
    /// replica that lost a claim can never become the owner. The reactors of a
    /// dead owner then stay with no owner for good.
    foreign_pending: Arc<RwLock<HashMap<TenantKey, PendingForeignLoad>>>,
    /// For each accumulator of a FOREIGN reactor: its reactor.
    ///
    /// The inject edge redirects by accumulator name, but the owner address is
    /// for each reactor. Only the graph declaration links the two, and the
    /// scheduler has it only at load. The key is `(tenant, name)`, as for all
    /// the other maps.
    foreign_accumulators: Arc<RwLock<HashMap<TenantKey, TenantKey>>>,
    /// Maps the graph key to the reactor key. So the operations that take a
    /// graph name (`unload_graph`, `list_graphs`) can find the reactor of the
    /// graph. The *value* is a full key, not a name. So a subscriber in one
    /// tenant that binds to a reactor with no tenant still points at that
    /// exact reactor entry.
    graph_to_reactor: Arc<RwLock<HashMap<TenantKey, TenantKey>>>,
    /// Maps the graph key to the node and edge topology as JSON, taken from
    /// the declaration at load. So the health API can show the DAG of the
    /// graph, with no need to read the made-up declaration of the reactor.
    graph_topologies: Arc<RwLock<HashMap<TenantKey, String>>>,
    /// The DAL that stores the state. Empty in tests. One call sets it, once:
    /// [`Self::with_dal`], or the `set_graph_scheduler` of a runner through
    /// [`Self::adopt_runner_store`] (CLOACINA-T-1224).
    dal: std::sync::OnceLock<crate::dal::unified::DAL>,
    /// A store that replaces the database for the state of reactors and
    /// accumulators (CLOACINA-T-1318). [`Self::with_state_store`] sets it.
    state_store: Option<crate::reactor::state_store::StateHandle>,
    /// The size limits of each reactor and its accumulators
    /// (CLOACINA-T-1327). They are the defaults, unless [`Self::with_limits`]
    /// set them (CLOACINA-T-1380). The same limits apply in a graph runner,
    /// in a server that runs reactors itself, and in embedded use.
    limits: crate::reactor::limits::ReactorLimits,
    /// The checkpoint sizes of the reactors whose state is in a database
    /// (CLOACINA-T-1380). The scheduler makes it at the first use, with
    /// `limits`.
    limit_book: std::sync::OnceLock<Arc<crate::reactor::state_store::LimitBook>>,
    /// The tenant under which a reactor with no tenant writes its
    /// `reactor_firings` rows (CLOACINA-T-1224). It comes with the DAL of the
    /// runner. So the firings of an embedded reactor reach the subscriptions
    /// of the runner.
    firing_tenant: std::sync::OnceLock<String>,
    /// The DAL of the schema of each tenant (CLOACINA-T-1080). With it, the
    /// reactors and accumulators of a tenant keep their state, firings and
    /// recovery events in the schema of that tenant. Then only a graph with no
    /// tenant uses `dal`.
    tenant_dals: Option<Arc<dyn TenantDals>>,
    /// The supervision loop, after [`Self::ensure_supervision`] starts it
    /// (CLOACINA-T-1227). The scheduler owns it, not a runner. One scheduler
    /// can serve many runners, and a runner can stop before the scheduler.
    supervision: std::sync::Mutex<Option<SupervisionLoop>>,
}

/// Gives the DAL of the schema of a tenant (CLOACINA-T-1080). A server sets
/// one on its graph scheduler. So the reactor state of each tenant is in the
/// schema of the tenant, not in the schema of the DAL of the scheduler.
#[async_trait::async_trait]
pub trait TenantDals: Send + Sync {
    /// The DAL of the schema of `tenant`, or why it does not open.
    async fn dal_for(&self, tenant: &str) -> Result<crate::dal::unified::DAL, String>;
}

impl ComputationGraphScheduler {
    pub fn new(registry: EndpointRegistry) -> Self {
        Self {
            registry,
            reactors: Arc::new(RwLock::new(HashMap::new())),
            graph_to_reactor: Arc::new(RwLock::new(HashMap::new())),
            graph_topologies: Arc::new(RwLock::new(HashMap::new())),
            dal: std::sync::OnceLock::new(),
            firing_tenant: std::sync::OnceLock::new(),
            state_store: None,
            limits: crate::reactor::limits::ReactorLimits::DEFAULT,
            limit_book: std::sync::OnceLock::new(),
            tenant_dals: None,
            ownership: None,
            foreign_reactors: Arc::new(RwLock::new(std::collections::HashSet::new())),
            foreign_accumulators: Arc::new(RwLock::new(HashMap::new())),
            foreign_pending: Arc::new(RwLock::new(HashMap::new())),
            supervision: std::sync::Mutex::new(None),
        }
    }

    /// Makes a scheduler with a DAL, to store state and to record health.
    pub fn with_dal(registry: EndpointRegistry, dal: crate::dal::unified::DAL) -> Self {
        Self {
            registry,
            reactors: Arc::new(RwLock::new(HashMap::new())),
            graph_to_reactor: Arc::new(RwLock::new(HashMap::new())),
            graph_topologies: Arc::new(RwLock::new(HashMap::new())),
            dal: std::sync::OnceLock::from(dal),
            firing_tenant: std::sync::OnceLock::new(),
            state_store: None,
            limits: crate::reactor::limits::ReactorLimits::DEFAULT,
            limit_book: std::sync::OnceLock::new(),
            tenant_dals: None,
            ownership: None,
            foreign_reactors: Arc::new(RwLock::new(std::collections::HashSet::new())),
            foreign_accumulators: Arc::new(RwLock::new(HashMap::new())),
            foreign_pending: Arc::new(RwLock::new(HashMap::new())),
            supervision: std::sync::Mutex::new(None),
        }
    }

    /// This scheduler, with the reactor state of the graphs of each tenant in
    /// the schema of that tenant (CLOACINA-T-1080). Set it before the first
    /// graph loads.
    pub fn with_tenant_dals(mut self, dals: Arc<dyn TenantDals>) -> Self {
        self.tenant_dals = Some(dals);
        self
    }

    /// The DAL that keeps the state, firings and recovery events of a graph
    /// of `tenant` (CLOACINA-T-1080). It is the DAL of the tenant when this
    /// scheduler has [`TenantDals`], else the DAL of the scheduler. A tenant
    /// DAL that does not open gives `None`. The graph then runs, and the
    /// scheduler keeps no state for it, not even in another schema.
    pub async fn state_dal_for(&self, tenant: Option<&str>) -> Option<crate::dal::unified::DAL> {
        match (&self.tenant_dals, tenant) {
            (Some(dals), Some(tenant)) => match dals.dal_for(tenant).await {
                Ok(dal) => Some(dal),
                Err(e) => {
                    warn!(
                        tenant = %tenant,
                        error = %e,
                        "the tenant's database could not be opened; the graph runs and its \
                         state, firings and recovery events are not kept (CLOACINA-T-1080)"
                    );
                    None
                }
            },
            _ => self.dal.get().cloned(),
        }
    }

    /// Where a reactor of `tenant` and its accumulators keep their state:
    /// the store [`Self::with_state_store`] set, else the database of
    /// [`Self::state_dal_for`].
    pub async fn state_store_for(
        &self,
        tenant: Option<&str>,
    ) -> Option<crate::reactor::state_store::StateHandle> {
        match &self.state_store {
            // A graph runner's store: its worker checks each checkpoint
            // against the limits before it hands it over.
            Some(store) => Some(store.clone()),
            None => {
                let store: crate::reactor::state_store::StateHandle =
                    self.state_dal_for(tenant).await?.into();
                Some(self.with_checkpoint_limits(store, tenant))
            }
        }
    }

    /// `store`, with the checkpoint sizes of the limits of this scheduler
    /// (CLOACINA-T-1380). With both sizes off, `store` as it is.
    fn with_checkpoint_limits(
        &self,
        store: crate::reactor::state_store::StateHandle,
        tenant: Option<&str>,
    ) -> crate::reactor::state_store::StateHandle {
        if self.limits.checkpoint_warn_bytes == 0 && self.limits.checkpoint_max_bytes == 0 {
            return store;
        }
        let book = self
            .limit_book
            .get_or_init(|| crate::reactor::state_store::LimitBook::new(self.limits))
            .clone();
        crate::reactor::state_store::StateHandle::new(Arc::new(
            crate::reactor::state_store::LimitedStateStore::new(store, book, tenant),
        ))
    }

    /// The size limits of the reactors of this scheduler.
    pub fn limits(&self) -> crate::reactor::limits::ReactorLimits {
        self.limits
    }

    /// The record of a reactor whose state is in a database, when its last
    /// write was over the checkpoint maximum (CLOACINA-T-1380). The store did
    /// not write it. The record has the bytes, the maximum and the largest
    /// accumulators. `None` for a reactor within the maximum, and for a
    /// reactor of a graph runner (its worker has the record).
    pub fn checkpoint_over_max(
        &self,
        tenant: Option<&str>,
        reactor: &str,
    ) -> Option<crate::reactor::limits::CheckpointOverMax> {
        self.limit_book.get()?.over_max(tenant, reactor)
    }

    /// Keeps the state of each reactor and accumulator of this scheduler in
    /// `store`, not in a database (CLOACINA-T-1318). A graph runner on an
    /// agent sets its memory store. `firing_tenant` is the tenant of the
    /// firings of a reactor with no tenant.
    pub fn with_state_store(
        mut self,
        store: crate::reactor::state_store::StateHandle,
        firing_tenant: Option<&str>,
    ) -> Self {
        self.state_store = Some(store);
        if let Some(tenant) = firing_tenant {
            let _ = self.firing_tenant.set(tenant.to_string());
        }
        self
    }

    /// Applies `limits` to each reactor and accumulator that this scheduler
    /// loads (CLOACINA-T-1327), in place of [`ReactorLimits::DEFAULT`]. They
    /// are the value limit, the cap of a `sequential` queue, and the
    /// checkpoint sizes of a reactor whose state is in a database
    /// (CLOACINA-T-1380). A graph runner sets the limits of its start. A
    /// server sets its `--reactor-*` settings, and embedded use sets what it
    /// needs.
    ///
    /// A field of 0 turns that limit off. Set it before the first reactor
    /// loads.
    ///
    /// [`ReactorLimits::DEFAULT`]: crate::reactor::limits::ReactorLimits::DEFAULT
    pub fn with_limits(mut self, limits: crate::reactor::limits::ReactorLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Gives this scheduler the database and the tenant of a runner, when it
    /// has no DAL of its own (CLOACINA-T-1224).
    /// `DefaultRunner::set_graph_scheduler` calls it. With them, a reactor
    /// writes a `reactor_firings` row on each firing. So the reactor poll of
    /// the runner starts the workflows that subscribe. A reactor with no
    /// tenant writes under `tenant`.
    ///
    /// The scheduler also keeps the state of reactors and accumulators in
    /// that database. It does not change a
    /// scheduler made with [`Self::with_dal`] (the scheduler of a server).
    /// Gives `true` when it took them.
    pub fn adopt_runner_store(&self, dal: crate::dal::unified::DAL, tenant: &str) -> bool {
        if self.dal.set(dal).is_err() {
            return false;
        }
        let _ = self.firing_tenant.set(tenant.to_string());
        true
    }

    /// The tenant of the `reactor_firings` rows of a reactor: its own, else
    /// the tenant of the runner that [`Self::adopt_runner_store`] gave
    /// (CLOACINA-T-1224).
    fn firing_tenant_for(&self, tenant_id: &Option<String>) -> Option<String> {
        tenant_id
            .clone()
            .or_else(|| self.firing_tenant.get().cloned())
    }

    /// CLOACINA-T-1053: a scheduler whose registry requires tenants (the
    /// scheduler of a server) refuses a graph or reactor with no tenant. Such
    /// a load gets the allow-all policy, which is for embedded use only.
    fn require_tenant(
        &self,
        kind: &str,
        name: &str,
        tenant_id: Option<&str>,
    ) -> Result<(), String> {
        if self.registry.tenants_required() && tenant_id.is_none() {
            return Err(format!(
                "{kind} '{name}' has no tenant: this scheduler requires a tenant for every graph and reactor"
            ));
        }
        Ok(())
    }

    /// Loads and starts a reactor with no subscribers.
    ///
    /// A second call with the same `(reactor_name, contract)` does nothing
    /// more. If a reactor with this name already runs and the contract is the
    /// same (accumulators, criteria, strategy, tenant_id), the call gives
    /// `Ok(())` and starts nothing. A different contract gives a precise
    /// error.
    ///
    /// With `register_aliases`, the caller adds more endpoint registry keys
    /// for the manual command channel of this reactor.
    /// [`load_graph`](Self::load_graph) adds the name of the first graph as an
    /// alias, so that `cloacinactl reactor force-fire <graph>` still works.
    /// Other callers (for example, the reconciler for packages with only a
    /// reactor) usually give `&[]` and use the name of the reactor.
    ///
    /// [`bind_graph_to_reactor`](Self::bind_graph_to_reactor) binds the
    /// subscribers, in a separate call.
    // A public method: a parameter struct would change its signature.
    #[allow(clippy::too_many_arguments)]
    pub async fn load_reactor(
        &self,
        reactor_name: String,
        accumulators: Vec<AccumulatorDeclaration>,
        criteria: ReactionMode,
        strategy: InputStrategy,
        tenant_id: Option<String>,
        register_aliases: Vec<String>,
        // CLOACINA-T-0830: optional packaged reactor-constructor reference. When
        // `Some(..)`, the named WASM constructor's `evaluate` becomes the
        // reactor's firing decider (via `ReactorRuntime::with_evaluator`), replacing
        // the `criteria`. Resolved once here and reused across restarts.
        constructor: Option<cloacina_computation_graph::ReactorConstructorRef>,
    ) -> Result<(), String> {
        self.load_reactor_in(
            reactor_name,
            accumulators,
            criteria,
            strategy,
            tenant_id,
            register_aliases,
            constructor,
            None,
        )
        .await
    }

    /// [`load_reactor`](Self::load_reactor) that resolves the constructor
    /// reference of the reactor in an EXPLICIT provider tree. `provider_root`
    /// is where the reconciler put the providers of the package. `None` keeps
    /// the ambient behaviour, for embedded use and tests.
    #[allow(clippy::too_many_arguments)]
    pub async fn load_reactor_in(
        &self,
        reactor_name: String,
        accumulators: Vec<AccumulatorDeclaration>,
        criteria: ReactionMode,
        strategy: InputStrategy,
        tenant_id: Option<String>,
        register_aliases: Vec<String>,
        constructor: Option<cloacina_computation_graph::ReactorConstructorRef>,
        provider_root: Option<&std::path::Path>,
    ) -> Result<(), String> {
        self.load_reactor_with_criteria(
            reactor_name,
            accumulators,
            criteria,
            strategy,
            tenant_id,
            register_aliases,
            constructor,
            provider_root,
            Vec::new(),
        )
        .await
    }

    /// [`load_reactor_in`](Self::load_reactor_in) whose criteria read only
    /// `criteria_sources` (CLOACINA-T-1189). An example is `#[reactor(criteria
    /// = when_all(a))]` on a reactor of `a` and `b`. Each name must be one of
    /// `accumulators`. Empty means each accumulator.
    #[allow(clippy::too_many_arguments)]
    pub async fn load_reactor_with_criteria(
        &self,
        reactor_name: String,
        accumulators: Vec<AccumulatorDeclaration>,
        criteria: ReactionMode,
        strategy: InputStrategy,
        tenant_id: Option<String>,
        register_aliases: Vec<String>,
        constructor: Option<cloacina_computation_graph::ReactorConstructorRef>,
        provider_root: Option<&std::path::Path>,
        criteria_sources: Vec<String>,
    ) -> Result<(), String> {
        self.require_tenant("reactor", &reactor_name, tenant_id.as_deref())?;
        if let Some(unknown) = criteria_sources
            .iter()
            .find(|name| !accumulators.iter().any(|a| &a.name == *name))
        {
            return Err(format!(
                "reactor '{reactor_name}': its criteria name accumulator '{unknown}', \
                 which is not one of its accumulators"
            ));
        }
        let provider_root = provider_root.map(|p| p.to_path_buf());

        // CLOACINA-T-0924: a load is a CLAIM, so it addresses the caller's own
        // `(tenant, name)` key exactly — never the untenanted fallback. A
        // tenant loading `R` gets its own `R` even if an untenanted `R` is
        // already running; with `tenant_id: None` (embedded) the key IS the
        // bare name, so this path is byte-for-byte what it was.
        let reactor_key = TenantKey::new(tenant_id.as_deref(), &reactor_name);

        // Idempotent path: matching contract → no-op.
        {
            let reactors = self.reactors.read().await;
            if let Some(existing) = reactors.get(&reactor_key) {
                let probe = ComputationGraphDeclaration {
                    name: reactor_name.clone(),
                    accumulators: accumulators.clone(),
                    reactor: ReactorDeclaration {
                        criteria,
                        strategy: strategy.clone(),
                        graph_fn: dummy_graph_fn(),
                        constructor: constructor.clone(),
                    },
                    tenant_id: tenant_id.clone(),
                    reactor_name: Some(reactor_name.clone()),
                    topology: None,
                };
                if let Err(e) = check_reactor_contract_matches(&existing.declaration, &probe) {
                    return Err(format!(
                        "reactor '{}' is already loaded with a different contract: {}",
                        reactor_name, e
                    ));
                }
                return Ok(());
            }
        }

        // CLOACINA-T-0851: claim cross-replica ownership BEFORE spawning anything.
        //
        // Placed here, alongside the other "resolve what can fail before we
        // spawn" work, for the same reason: losing the claim after the reactor
        // and its accumulators are running would mean tearing down a live
        // reactor, and a partially-wired teardown is how endpoints get left
        // registered for something that is no longer running.
        //
        // `ownership == None` — embedded, sqlite, single replica — skips this
        // entirely and the path below is byte-for-byte what it was.
        //
        // NOT acquiring the lock is a normal outcome, not an error: another
        // replica owns this reactor. The load still SUCCEEDS, because the
        // package is legitimately present on this replica; it simply does not
        // run the reactor here. Returning an error instead would make a
        // correctly-functioning multi-replica deployment look like a failed
        // deployment on every replica but one.
        if let Some(ownership) = self.ownership.as_ref() {
            let id = crate::reactor::ownership::ReactorId::from(&reactor_key);
            match ownership.claim(&id).await {
                Ok(true) => {
                    tracing::info!(reactor = %reactor_key, "reactor ownership claimed");
                }
                Ok(false) => {
                    tracing::info!(
                        reactor = %reactor_key,
                        "reactor owned by another replica; not starting it here"
                    );
                    self.foreign_reactors
                        .write()
                        .await
                        .insert(reactor_key.clone());
                    // Record which FOREIGN reactor each of this graph's
                    // accumulators belongs to. The inject edge needs this: an
                    // inject names an ACCUMULATOR, but owner addresses are
                    // published per REACTOR, and only the declaration — which
                    // we have right here and the routes never see — links the
                    // two. Without this map a non-owner cannot compute where to
                    // redirect, and every miss would fall back to the outbox.
                    {
                        let mut fa = self.foreign_accumulators.write().await;
                        for acc in &accumulators {
                            fa.insert(
                                TenantKey::new(tenant_id.as_deref(), &acc.name),
                                reactor_key.clone(),
                            );
                        }
                    }
                    // Stash everything needed to COMPLETE this load later.
                    // Losing a claim is not the end of the story: when the
                    // owner dies its lock auto-releases, and the watchdog tick
                    // attempts takeover (`try_takeover_foreign_reactors`).
                    // Without this stash a loser could never become the owner
                    // — observed live in the k8s lane: killing the owner left
                    // the reactor unclaimed forever, because nothing on the
                    // surviving replica ever retried.
                    self.foreign_pending.write().await.insert(
                        reactor_key.clone(),
                        PendingForeignLoad {
                            reactor_name,
                            accumulators,
                            criteria,
                            strategy,
                            tenant_id,
                            register_aliases,
                            constructor,
                            provider_root,
                            pending_binds: Vec::new(),
                            criteria_sources,
                        },
                    );
                    return Ok(());
                }
                Err(e) => {
                    // Fail the load rather than starting an unowned reactor. If
                    // we cannot reach Postgres to claim, we equally cannot know
                    // that nobody else holds it, and starting anyway is the
                    // split-brain this mechanism exists to prevent.
                    return Err(format!(
                        "reactor '{reactor_key}': could not determine ownership: {e}"
                    ));
                }
            }
        }

        self.spawn_reactor_claimed(
            reactor_name,
            accumulators,
            criteria,
            strategy,
            tenant_id,
            register_aliases,
            constructor,
            provider_root,
            criteria_sources,
        )
        .await
    }

    /// Starts a reactor whose claim this replica ALREADY HOLDS, or that needs
    /// no claim (embedded use, one replica). It is apart from
    /// [`load_reactor_in`], so the takeover path can start a reactor with no
    /// second claim. A session can take an advisory lock again, and each take
    /// adds one to its count. Two claims leave the count at 2, and a release
    /// only takes one off. Then the replica still owns the reactor, but
    /// believes that it released it.
    #[allow(clippy::too_many_arguments)]
    // Cognitive complexity 37 (limit 25): CLOACINA-T-1549 splits this function.
    #[allow(clippy::cognitive_complexity)]
    async fn spawn_reactor_claimed(
        &self,
        reactor_name: String,
        accumulators: Vec<AccumulatorDeclaration>,
        criteria: ReactionMode,
        strategy: InputStrategy,
        tenant_id: Option<String>,
        register_aliases: Vec<String>,
        constructor: Option<cloacina_computation_graph::ReactorConstructorRef>,
        provider_root: Option<std::path::PathBuf>,
        criteria_sources: Vec<String>,
    ) -> Result<(), String> {
        let reactor_key = TenantKey::new(tenant_id.as_deref(), &reactor_name);
        let criteria_sources: Vec<SourceName> =
            criteria_sources.iter().map(SourceName::new).collect();
        // CLOACINA-T-1080: the reactor and its accumulators keep their state
        // in the tenant's own schema.
        let state_dal = self.state_store_for(tenant_id.as_deref()).await;

        // CLOACINA-T-1381: where an event is stored only at a later
        // checkpoint (a graph runner), a stream source that commits by
        // itself is refused before anything starts.
        if state_dal
            .as_ref()
            .is_some_and(|store| store.stores_at_a_checkpoint())
            && let Some(refused) = accumulators
                .iter()
                .find(|a| a.factory.commit_mode().as_deref() == Some(COMMIT_MODE_AUTO))
        {
            return Err(auto_commit_refusal(&refused.name));
        }

        // CLOACINA-T-0830: resolve the reactor-constructor reference (if any) into a
        // live firing decider BEFORE we spawn anything, so a bad constructor ref
        // fails the load cleanly instead of leaving a half-wired reactor running.
        // The resolved decider is reused on restart (stored on `RunningGraph`).
        let evaluator = resolve_reactor_evaluator(&constructor, provider_root).await?;

        // CLOACINA-T-0921: every endpoint this reactor registers is keyed by
        // `(tenant, name)` and stamped with this owner, so a same-named
        // endpoint in another tenant is a separate entry and a same-named
        // endpoint owned by another reactor in the SAME tenant is rejected.
        let owner = crate::reactor::endpoints::EndpointOwner::new(
            tenant_id.clone(),
            // Package provenance is not threaded into `load_reactor` today; the
            // reactor name is the discriminator. See CLOACINA-T-0921 deferrals.
            None,
            reactor_name.clone(),
        );

        let (shutdown_tx, shutdown_rx) = shutdown_signal();
        let stored_shutdown_rx = shutdown_rx.clone();

        // Create boundary channel (all accumulators → reactor)
        let (boundary_tx, boundary_rx) = mpsc::channel(256);
        let stored_boundary_tx = boundary_tx.clone();

        // Collect expected source names for WhenAll seeding
        let expected_sources: Vec<SourceName> = accumulators
            .iter()
            .map(|a| SourceName::new(&a.name))
            .collect();

        // Spawn accumulators with health and DAL wiring
        let mut accumulator_handles: Vec<(String, JoinHandle<()>)> = Vec::new();
        let mut acc_health_rxs: Vec<(
            String,
            watch::Receiver<crate::accumulator::AccumulatorHealth>,
        )> = Vec::new();
        for acc_decl in &accumulators {
            let (health_tx, health_rx) = health_channel();
            acc_health_rxs.push((acc_decl.name.clone(), health_rx.clone()));

            let freshness = crate::accumulator::FreshnessHandle::new();
            let spawn_config = AccumulatorSpawnConfig {
                dal: state_dal.clone(),
                health_tx: Some(health_tx),
                graph_name: reactor_name.clone(),
                freshness: freshness.clone(),
                value_max_bytes: self.limits.value_max_bytes,
            };

            let (socket_tx, handle) = acc_decl.factory.spawn(
                acc_decl.name.clone(),
                boundary_tx.clone(),
                shutdown_rx.clone(),
                spawn_config,
            );

            // CLOACINA-T-0921: a name already claimed by a DIFFERENT owner in
            // this tenant is a load-time rejection. Tear down what we already
            // spawned so a rejected load leaves nothing half-wired behind.
            if let Err(e) = self
                .registry
                .register_accumulator(&owner, acc_decl.name.clone(), socket_tx)
                .await
            {
                let _ = shutdown_tx.send(true);
                for (spawned, _) in &accumulator_handles {
                    self.registry.deregister_accumulator(&owner, spawned).await;
                }
                return Err(format!(
                    "reactor '{}' cannot be loaded: {}",
                    reactor_name, e
                ));
            }
            self.registry
                .register_accumulator_health(&owner, acc_decl.name.clone(), health_rx)
                .await;
            self.registry
                .register_accumulator_freshness(&owner, acc_decl.name.clone(), freshness)
                .await;
            // COLLIERY-I-0127 follow-up: self-register discoverability metadata
            // (the reactor this accumulator feeds + owning tenant) so the
            // discovery API can surface the relationship, not just the name.
            self.registry
                .register_accumulator_meta(
                    &owner,
                    acc_decl.name.clone(),
                    crate::reactor::endpoints::AccumulatorDescriptor {
                        reactor: reactor_name.clone(),
                        tenant_id: tenant_id.clone(),
                    },
                )
                .await;

            accumulator_handles.push((acc_decl.name.clone(), handle));
        }

        // Manual command channel + reactor health channel
        let (manual_tx, manual_rx) = mpsc::channel(64);
        let (reactor_health_tx, reactor_health_rx) = reactor_health_channel();

        // Empty subscribers map; subscribers bind via `bind_graph_to_reactor`
        // after load_reactor returns. The dispatcher walks the (currently
        // empty) map and returns Completed — the reactor still fires-and-
        // counts even with zero subscribers.
        let subscribers: ReactorSubscribers = Arc::new(RwLock::new(HashMap::new()));
        let dispatcher = make_subscriber_dispatcher(reactor_name.clone(), subscribers.clone());

        let mut reactor = ReactorRuntime::new(
            dispatcher,
            criteria,
            strategy.clone(),
            boundary_rx,
            manual_rx,
            shutdown_rx,
        )
        .with_graph_name(reactor_name.clone())
        .with_health(reactor_health_tx)
        .with_expected_sources(expected_sources)
        .with_criteria_sources(criteria_sources.clone())
        .with_accumulator_health(acc_health_rxs)
        .with_tenant_id(tenant_id.clone())
        .with_firing_tenant(self.firing_tenant_for(&tenant_id))
        .with_queue_limit(self.limits.queue_max_bytes);

        // CLOACINA-T-0830: a resolved reactor-constructor decider replaces the
        // built-in WhenAny/WhenAll criteria — the WASM guest's `evaluate` decides
        // firing. The native path leaves `evaluator` as `None` (unchanged).
        if let Some(ref ev) = evaluator {
            reactor = reactor.with_evaluator(ev.clone());
        }

        if let Some(ref dal) = state_dal {
            reactor = reactor.with_state_store(dal.clone());
        }

        let reactor_shared = reactor.handle();

        // Register reactor under its name + any aliases. Both keys point at
        // the same manual channel + handle.
        let mut endpoint_registry_keys = vec![reactor_name.clone()];
        let mut registration_failure: Option<String> = None;
        if let Err(e) = self
            .registry
            .register_reactor(
                &owner,
                reactor_name.clone(),
                manual_tx.clone(),
                reactor_shared.clone(),
            )
            .await
        {
            registration_failure = Some(e.to_string());
        }
        if registration_failure.is_none() {
            for alias in &register_aliases {
                if alias != &reactor_name {
                    if let Err(e) = self
                        .registry
                        .register_reactor(
                            &owner,
                            alias.clone(),
                            manual_tx.clone(),
                            reactor_shared.clone(),
                        )
                        .await
                    {
                        registration_failure = Some(e.to_string());
                        break;
                    }
                    endpoint_registry_keys.push(alias.clone());
                }
            }
        }
        // CLOACINA-T-0921: unwind the whole load if any endpoint name was
        // already claimed by another owner in this tenant.
        if let Some(e) = registration_failure {
            let _ = shutdown_tx.send(true);
            for key in &endpoint_registry_keys {
                self.registry.deregister_reactor(&owner, key).await;
            }
            for (spawned, _) in &accumulator_handles {
                self.registry.deregister_accumulator(&owner, spawned).await;
            }
            return Err(format!(
                "reactor '{}' cannot be loaded: {}",
                reactor_name, e
            ));
        }

        // Set auth policies based on package tenant ownership.
        let acc_policy = match &tenant_id {
            Some(tid) => AccumulatorAuthPolicy::for_tenant(tid),
            None => AccumulatorAuthPolicy::allow_all(),
        };
        let reactor_policy = match &tenant_id {
            Some(tid) => ReactorAuthPolicy::for_tenant(tid),
            None => ReactorAuthPolicy::allow_all(),
        };
        for acc_decl in &accumulators {
            self.registry
                .set_accumulator_policy(&owner, acc_decl.name.clone(), acc_policy.clone())
                .await;
        }
        for key in &endpoint_registry_keys {
            self.registry
                .set_reactor_policy(&owner, key.clone(), reactor_policy.clone())
                .await;
        }

        let reactor_handle = tokio::spawn(reactor.run());

        info!(reactor = %reactor_name, "reactor loaded and running");

        // Synthetic anchoring declaration. Contract fields (accumulators,
        // criteria, strategy, tenant_id) are read on the idempotent path and
        // by the supervisor's restart logic. `name` carries the reactor's
        // name for logging/restart purposes.
        let anchor = ComputationGraphDeclaration {
            name: reactor_name.clone(),
            accumulators,
            reactor: ReactorDeclaration {
                criteria,
                strategy,
                graph_fn: dummy_graph_fn(),
                // Preserve the constructor ref on the anchor for fidelity; the
                // restart path reuses the already-resolved `evaluator` rather
                // than re-resolving from this, but keeping it keeps the anchor an
                // honest record of how the reactor was declared (CLOACINA-T-0830).
                constructor,
            },
            tenant_id,
            reactor_name: Some(reactor_name.clone()),
            topology: None,
        };

        let running = RunningGraph {
            shutdown_tx,
            shutdown_rx: stored_shutdown_rx,
            boundary_tx: stored_boundary_tx,
            accumulator_handles,
            reactor_handle,
            reactor_shared,
            reactor_health_rx: Some(reactor_health_rx),
            declaration: anchor,
            owner,
            subscribers,
            endpoint_registry_keys,
            failure_counts: HashMap::new(),
            last_success: HashMap::new(),
            evaluator,
            criteria_sources,
        };

        self.reactors.write().await.insert(reactor_key, running);
        Ok(())
    }

    /// Binds a graph as one more subscriber of a loaded reactor.
    ///
    /// The reactor must load first, with [`load_reactor`](Self::load_reactor)
    /// or through [`load_graph`](Self::load_graph). This call starts no
    /// reactor. It gives an error when no reactor of the name runs, or when a
    /// graph with the same name has a bind already.
    ///
    /// `scope` is the *tenant of the bind*. The graph takes the key of
    /// `scope`. The call **resolves** the upstream reactor in `scope`: in its
    /// own tenant first, then the reactor with no tenant (embedded use, or
    /// from before tenants). So a tenant can subscribe to an upstream with no
    /// tenant, but never to the upstream of another tenant.
    pub async fn bind_graph_to_reactor(
        &self,
        graph_name: String,
        reactor_name: String,
        scope: TenantScope<'_>,
        graph_fn: CompiledGraphFn,
    ) -> Result<(), String> {
        self.require_tenant("graph", &graph_name, scope.tenant_id)?;
        let graph_key = scope.own_key(&graph_name);
        {
            let g2r = self.graph_to_reactor.read().await;
            if g2r.contains_key(&graph_key) {
                return Err(format!("graph '{}' already loaded", graph_name));
            }
        }

        let reactor_key = {
            let reactors = self.reactors.read().await;
            let reactor_key = resolve_tenant_key(&*reactors, scope, &reactor_name)
                .map_err(|_| format!("reactor '{}' is not loaded", reactor_name))?;
            let existing = reactors
                .get(&reactor_key)
                .ok_or_else(|| format!("reactor '{}' is not loaded", reactor_name))?;
            let mut subs = existing.subscribers.write().await;
            // The per-reactor subscriber map is keyed by bare graph name (the
            // dispatcher labels results with it). The `graph_to_reactor`
            // pre-check above already rejects a same-tenant duplicate, so a
            // name that is still present here means a DIFFERENT tenant bound a
            // same-named graph to this same (necessarily untenanted) reactor.
            // Refuse loudly rather than silently replacing their graph_fn.
            if subs.contains_key(&graph_name) {
                return Err(format!(
                    "graph '{}' is already bound to reactor '{}' by another tenant; \
                     rename the graph or load a tenant-scoped reactor",
                    graph_name, reactor_name
                ));
            }
            subs.insert(graph_name.clone(), graph_fn);
            drop(subs);
            reactor_key
        };
        self.graph_to_reactor
            .write()
            .await
            .insert(graph_key, reactor_key);

        info!(
            graph = %graph_name,
            reactor = %reactor_name,
            tenant = %scope.tenant_id.unwrap_or("<untenanted>"),
            "graph bound to reactor"
        );
        Ok(())
    }

    /// Loads and starts a computation graph.
    ///
    /// This is a thin wrapper over [`load_reactor`](Self::load_reactor) and
    /// [`bind_graph_to_reactor`](Self::bind_graph_to_reactor). It keeps the
    /// contract of the callers of the bundled form: the tests, and the
    /// packages from before packages with only a reactor. One call loads the
    /// reactor and binds the graph. Callers with reactors of their own, such
    /// as the reconciler, call the two functions.
    pub async fn load_graph(&self, decl: ComputationGraphDeclaration) -> Result<(), String> {
        self.load_graph_in(decl, None).await
    }

    /// [`load_graph`](Self::load_graph) that resolves the reactor constructor
    /// of the declaration in an EXPLICIT provider tree. The tree is the
    /// directory that the reconciler made for the package of the graph.
    pub async fn load_graph_in(
        &self,
        decl: ComputationGraphDeclaration,
        provider_root: Option<&std::path::Path>,
    ) -> Result<(), String> {
        let name = decl.name.clone();
        self.require_tenant("graph", &name, decl.tenant_id.as_deref())?;
        // Resolve the reactor identity. `Some(...)` from a split-form caller
        // (CLOACINA-T-0544 M2: cross-package fan-out) lets multiple graphs share a
        // reactor by name. `None` (today's bundled-form path) synthesizes a
        // per-graph reactor name preserving the 1:1 reactor-per-graph
        // behavior.
        let reactor_name = decl
            .reactor_name
            .clone()
            .unwrap_or_else(|| format!("__Reactor_{}", name));
        // CLOACINA-T-0924: the declaration's tenant is the scope for everything
        // this load claims. `None` (embedded / bundled-form tests) keeps the
        // untenanted keys the pre-T-0924 code used.
        let scope = TenantScope::of(decl.tenant_id.as_deref());
        let graph_key = scope.own_key(&name);

        // Pre-check: reject re-loading the same graph regardless of which
        // reactor it was bound to. (load_reactor + bind_graph_to_reactor
        // would catch this too, but doing it here keeps the error message
        // precise.) Scoped to this tenant — another tenant's same-named graph
        // is a different entry entirely.
        {
            let g2r = self.graph_to_reactor.read().await;
            if g2r.contains_key(&graph_key) {
                return Err(format!("graph '{}' already loaded", name));
            }
        }

        // Capture this graph's node/edge topology so the health API can render
        // its DAG. Keyed by graph name; cleaned up in `unload_graph`. Safe to
        // record here — `list_graphs`/`get_graph` only read it for graphs that
        // are also in `graph_to_reactor`, so a failed load below never leaks a
        // visible entry. (CLOACINA-T-0673)
        if let Some(topology) = decl.topology.clone() {
            self.graph_topologies
                .write()
                .await
                .insert(graph_key.clone(), topology);
        }

        // Cross-package subscriber path: when the named reactor is
        // already loaded by an earlier package and this declaration's
        // accumulators is empty, the package is binding to an upstream
        // reactor it does not own. Skip `load_reactor` (its idempotent
        // contract check would reject the empty-vs-populated mismatch)
        // and bind directly. The publisher's accumulator factories
        // remain authoritative; the subscriber just adds itself to the
        // subscribers map.
        if decl.reactor_name.is_some() && decl.accumulators.is_empty() {
            let already_loaded = {
                let reactors = self.reactors.read().await;
                resolve_tenant_key(&*reactors, scope, &reactor_name).is_ok()
            };
            if already_loaded {
                return self
                    .bind_graph_to_reactor(name, reactor_name, scope, decl.reactor.graph_fn)
                    .await;
            }
        }

        // Load (or join) the reactor. We register the graph's name as an
        // alias so `cloacinactl reactor force-fire <graph>` keeps working
        // for bundled-form callers and for the first graph that names a
        // shared reactor (CLOACINA-T-0544 M2 surface promise).
        self.load_reactor_in(
            reactor_name.clone(),
            decl.accumulators.clone(),
            decl.reactor.criteria,
            decl.reactor.strategy.clone(),
            decl.tenant_id.clone(),
            vec![name.clone()],
            decl.reactor.constructor.clone(),
            provider_root,
        )
        .await?;

        // CLOACINA-T-0851: if another replica owns this reactor, nothing was
        // started here, so there is nothing to bind to. Binding would fail with
        // "reactor not loaded" — technically true, but it would report a
        // correctly-functioning multi-replica deployment as a broken load on
        // every replica except the owner.
        {
            let key = TenantKey::new(decl.tenant_id.as_deref(), &reactor_name);
            if self.foreign_reactors.read().await.contains(&key) {
                tracing::debug!(
                    reactor = %key,
                    graph = %name,
                    "graph loaded but its reactor is owned by another replica; not binding here"
                );
                // Stash the bind for takeover: if this replica later claims
                // the reactor, it must replay this subscription or the taken-
                // over reactor fires into nothing (`CompiledGraphFn` is an
                // Arc, so storing it is a refcount bump, not a copy).
                if let Some(pending) = self.foreign_pending.write().await.get_mut(&key) {
                    pending
                        .pending_binds
                        .push((name.to_string(), decl.reactor.graph_fn));
                }
                return Ok(());
            }
        }

        self.bind_graph_to_reactor(name, reactor_name, scope, decl.reactor.graph_fn)
            .await
    }

    /// Unbinds a graph from its reactor, with no effect on the reactor.
    ///
    /// The graph is no longer a subscriber. The reactor and its accumulators
    /// continue to run, ready for new subscribers. Reactors are units of
    /// their own: a bind or an unbind does not start or stop a reactor.
    ///
    /// The call resolves `name` in `scope` (its own tenant, then the entry
    /// with no tenant). So a caller can only unbind a graph that it can see.
    /// Gives the full [`TenantKey`] of the reactor of the graph.
    pub async fn unbind_graph_from_reactor(
        &self,
        name: &str,
        scope: TenantScope<'_>,
    ) -> Result<TenantKey, String> {
        let reactor_key = {
            let mut g2r = self.graph_to_reactor.write().await;
            let graph_key = resolve_tenant_key(&*g2r, scope, name)
                .map_err(|_| format!("graph '{}' not loaded", name))?;
            // Drop the cached topology for this graph. (CLOACINA-T-0673)
            self.graph_topologies.write().await.remove(&graph_key);
            g2r.remove(&graph_key)
                .ok_or_else(|| format!("graph '{}' not loaded", name))?
        };

        let remaining = {
            let reactors = self.reactors.read().await;
            if let Some(running) = reactors.get(&reactor_key) {
                let mut subs = running.subscribers.write().await;
                subs.remove(name);
                subs.len()
            } else {
                // graph_to_reactor pointed at a missing reactor — surface as
                // an error rather than silently no-oping.
                return Err(format!(
                    "graph '{}' was bound to reactor '{}' but the reactor is not loaded",
                    name, reactor_key.name
                ));
            }
        };

        info!(
            graph = %name,
            reactor = %reactor_key,
            remaining_subscribers = remaining,
            "graph unbound from reactor"
        );
        Ok(reactor_key)
    }

    /// The advice at the end of the refusal of [`Self::unload_reactor`] when
    /// the reactor has subscribers. The package unload gives its own advice,
    /// in place of this one (CLOACINA-T-1242).
    pub(crate) const UNBIND_ADVICE: &'static str = "; unbind them first";

    /// Stops a reactor and its accumulators. It refuses when the reactor has
    /// a subscriber: operators must unbind the subscribers first. This guard
    /// makes reactors safe as units of their own. A reactor never goes away
    /// under a graph that still declares it as its upstream.
    ///
    /// The call resolves `reactor_name` in `scope`. A tenant can only stop its
    /// own reactor, or a reactor with no tenant that it can reach. For it, the
    /// reactor of the same name of another tenant is "not loaded".
    pub async fn unload_reactor(
        &self,
        reactor_name: &str,
        scope: TenantScope<'_>,
    ) -> Result<(), String> {
        // Snapshot subscribers under read lock so we can build a precise
        // error message if any remain.
        let reactor_key = {
            let reactors = self.reactors.read().await;
            resolve_tenant_key(&*reactors, scope, reactor_name)
                .map_err(|_| format!("reactor '{}' not loaded", reactor_name))?
        };
        let subscriber_names: Vec<String> = {
            let reactors = self.reactors.read().await;
            match reactors.get(&reactor_key) {
                Some(running) => running.subscribers.read().await.keys().cloned().collect(),
                None => return Err(format!("reactor '{}' not loaded", reactor_name)),
            }
        };
        if !subscriber_names.is_empty() {
            return Err(format!(
                "reactor '{}' has {} bound subscriber(s): {:?}{}",
                reactor_name,
                subscriber_names.len(),
                subscriber_names,
                Self::UNBIND_ADVICE
            ));
        }

        let running = {
            let mut reactors = self.reactors.write().await;
            reactors
                .remove(&reactor_key)
                .ok_or_else(|| format!("reactor '{}' not loaded", reactor_name))?
        };

        self.teardown_running(running, reactor_name).await;
        Ok(())
    }

    /// Stores the state of each reactor of this scheduler now, with each
    /// boundary that its accumulators sent (CLOACINA-T-1320). The call puts a
    /// barrier on the boundary channel of each reactor, behind the boundaries
    /// in it. The reactor stores its state when it gets to the barrier. The
    /// call returns when each reactor has done so. A graph runner calls it
    /// before it takes a checkpoint. So the checkpoint holds what the reactor
    /// took in.
    ///
    /// A reactor whose boundary channel stays full for `wait` gets no barrier
    /// (CLOACINA-T-1327). A `sequential` reactor at its queue cap takes no
    /// boundary, and the caller must not wait for it for ever.
    pub async fn persist_barrier(&self, wait: std::time::Duration) -> Result<(), String> {
        let mut waits = Vec::new();
        {
            let reactors = self.reactors.read().await;
            for (key, running) in reactors.iter() {
                let permit = match tokio::time::timeout(wait, running.boundary_tx.reserve()).await {
                    Ok(Ok(permit)) => permit,
                    Ok(Err(_)) => return Err(format!("reactor '{key}' takes no boundaries")),
                    Err(_) => {
                        return Err(format!("reactor '{key}' took no boundary within {wait:?}"));
                    }
                };
                // The waiter and its barrier go in together, so each
                // barrier answers its own waiter.
                let (tx, rx) = tokio::sync::oneshot::channel();
                running
                    .reactor_shared
                    .barriers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back(tx);
                permit.send((
                    SourceName::new(crate::reactor::runtime::PERSIST_BARRIER_SOURCE),
                    Vec::new(),
                ));
                waits.push((key.to_string(), rx));
            }
        }
        for (key, rx) in waits {
            match tokio::time::timeout(wait, rx).await {
                Ok(Ok(())) => {}
                _ => return Err(format!("reactor '{key}' did not persist within {wait:?}")),
            }
        }
        Ok(())
    }

    /// Sets the owner of each reactor among the replicas (CLOACINA-A-0012).
    ///
    /// Only `cloacina-server` on Postgres calls it, at each start. With one
    /// replica, each claim succeeds. With no call (embedded use, SQLite), the
    /// behaviour stays as it was.
    pub fn set_ownership(
        &mut self,
        ownership: Arc<dyn crate::reactor::ownership::ReactorOwnership>,
    ) {
        self.ownership = Some(ownership);
    }

    /// Whether the scheduler has an owner of reactors among the replicas.
    pub fn has_ownership_coordination(&self) -> bool {
        self.ownership.is_some()
    }

    /// If `accumulator` is of a reactor that another replica owns, gives the
    /// key of that reactor. The caller can then find the address of the owner
    /// and redirect. `None` means "not known as foreign": the accumulator is
    /// here, or does not exist. The caller tells those two apart as before.
    ///
    /// CLOACINA-T-1053: `scope` is the caller. The search across tenants is
    /// for an admin (`scope.is_admin`), not for each caller with no tenant. A
    /// key with no tenant that is not an admin finds nothing here.
    pub async fn foreign_reactor_for_accumulator(
        &self,
        scope: TenantScope<'_>,
        accumulator: &str,
    ) -> Option<crate::TenantKey> {
        let fa = self.foreign_accumulators.read().await;
        if let Some(hit) = fa.get(&TenantKey::new(scope.tenant_id, accumulator)) {
            return Some(hit.clone());
        }
        // Admin caller (the bootstrap key carries no tenant): resolve by
        // name across tenants when UNIQUE, mirroring the endpoint registry's
        // admin-scope semantics. Found live on a real cluster: the bootstrap
        // key (tenant_id=None) injected into an accumulator whose reactor was
        // loaded under Some("public") — the exact-key lookup missed, so the
        // redirect never happened and an admin inject at a non-owner 404'd
        // while the same inject at the owner returned 200. Ambiguity stays
        // None: silently picking one tenant's reactor would misroute another's
        // events, which is worse than the outbox fallback.
        if scope.is_admin {
            let mut matches = fa.iter().filter(|(k, _)| k.name == accumulator);
            if let Some((_, reactor_key)) = matches.next()
                && matches.next().is_none()
            {
                return Some(reactor_key.clone());
            }
        }
        None
    }

    /// One watchdog tick: check what we believe we own, and act on the
    /// result.
    ///
    /// Gives the stopped reactors. The list is empty when all is well, or when
    /// the scheduler has no owner of reactors. Callers call this on a timer.
    /// It is one tick and not a loop, so the caller controls the rate and the
    /// test.
    ///
    /// CLOACINA-A-0012 amendment 1 says why a long-held lock needs a check.
    /// `OwnershipWatchdog` says why checks that fail for a long time count as
    /// a loss, not as health.
    pub async fn ownership_watchdog_tick(
        &self,
        watchdog: &mut crate::reactor::ownership::OwnershipWatchdog,
    ) -> Vec<crate::reactor::ownership::ReactorId> {
        use crate::reactor::ownership::WatchdogAction;

        let Some(ownership) = self.ownership.as_ref() else {
            return Vec::new();
        };

        let check = ownership.verify().await;
        let believed = ownership.believed_owned().await;

        let halted = match watchdog.observe(check, &believed) {
            WatchdogAction::Continue => Vec::new(),
            WatchdogAction::StopReactors(lost) => {
                tracing::warn!(
                    count = lost.len(),
                    "ownership lost for reactors; halting them"
                );
                self.halt_unowned_reactors(&lost).await
            }
            WatchdogAction::StopAllPresumedLost(all) => {
                tracing::error!(
                    count = all.len(),
                    "ownership UNVERIFIABLE for too long — presuming loss and halting every \
                     reactor this replica believed it owned"
                );
                self.halt_unowned_reactors(&all).await
            }
        };

        // TAKEOVER: the other half of failover. The halt path above handles
        // "we lost a reactor we were running"; this handles "someone else's
        // reactor is now claimable". A dead owner's session drops and Postgres
        // releases its locks — but nothing else ever retries the claim, so
        // without this pass a reactor whose owner died stays unclaimed FOREVER
        // (observed live: kill the owner, and no survivor claimed within 90s,
        // because no survivor ever tried).
        self.try_takeover_foreign_reactors().await;

        halted
    }

    /// Tries to claim each reactor that this replica recorded as foreign. For
    /// each claim that it wins, it COMPLETES the stored load.
    // Cognitive complexity 44 (limit 25): CLOACINA-T-1549 splits this function.
    #[allow(clippy::cognitive_complexity)]
    async fn try_takeover_foreign_reactors(&self) {
        let Some(ownership) = self.ownership.as_ref() else {
            return;
        };
        let candidates: Vec<TenantKey> =
            self.foreign_pending.read().await.keys().cloned().collect();

        for key in candidates {
            let id = crate::reactor::ownership::ReactorId::from(&key);
            match ownership.claim(&id).await {
                Ok(true) => {}
                // Still owned elsewhere — the ordinary case; try next tick.
                Ok(false) => continue,
                Err(e) => {
                    // NEVER swallow this. A claim error every tick is how a
                    // dead ownership connection presents on a replica that
                    // owns nothing (verify short-circuits on an empty believed
                    // set, so nothing else would ever notice) — and a silent
                    // `continue` here turns "takeover is broken" into "no logs
                    // at all", which cost a full cluster run to even suspect.
                    tracing::warn!(reactor = %key, "takeover claim attempt failed: {e}");
                    continue;
                }
            }

            // Claim won: take the stored load OUT before spawning, so a
            // concurrent tick cannot double-spawn from the same entry.
            let Some(pending) = self.foreign_pending.write().await.remove(&key) else {
                // Raced another tick that already took it; release the extra
                // claim this iteration acquired (advisory locks are re-entrant
                // per session, so this claim stacked a second count).
                let _ = ownership.release(&id).await;
                continue;
            };

            tracing::info!(reactor = %key, "took over reactor from a dead owner");
            let binds = pending.pending_binds;
            let spawned = self
                .spawn_reactor_claimed(
                    pending.reactor_name,
                    pending.accumulators,
                    pending.criteria,
                    pending.strategy,
                    pending.tenant_id,
                    pending.register_aliases,
                    pending.constructor,
                    pending.provider_root,
                    pending.criteria_sources,
                )
                .await;
            if let Err(e) = spawned {
                // Spawn failed while we HOLD the lock: release it so another
                // replica can try, and forget the local foreign markers were
                // ever cleared — the entry is gone, so a reload (reconciler)
                // re-records it. Holding a lock for a reactor we failed to
                // start is the worst state: nobody else can claim and we run
                // nothing.
                tracing::error!(reactor = %key, "takeover spawn failed: {e}; releasing the claim");
                let _ = ownership.release(&id).await;
                continue;
            }

            // The reactor now runs HERE: it is no longer foreign, and the
            // accumulator→reactor redirect entries for it must go, or this
            // replica would 307 injects away from itself.
            self.foreign_reactors.write().await.remove(&key);
            self.foreign_accumulators
                .write()
                .await
                .retain(|_, v| v != &key);

            // Replay the graph subscriptions the original load skipped.
            for (graph_name, graph_fn) in binds {
                let scope = match key.tenant_id.as_deref() {
                    Some(t) => crate::TenantScope::tenant(t),
                    None => crate::TenantScope::untenanted(),
                };
                if let Err(e) = self
                    .bind_graph_to_reactor(graph_name.clone(), key.name.clone(), scope, graph_fn)
                    .await
                {
                    tracing::error!(
                        reactor = %key,
                        graph = %graph_name,
                        "takeover bind failed: {e}"
                    );
                }
            }
        }
    }

    /// Stops a reactor that the caller ALREADY took out of the `reactors` map,
    /// and releases all that it owned.
    ///
    /// A stop after a lost claim and a usual unload share this ONE function.
    /// A second copy can change apart from this one. It would then forget a
    /// deregistration, and the endpoint registry still shows a stopped
    /// reactor.
    ///
    /// The caller decides if the reactor can stop. This function stops it
    /// with no condition.
    async fn teardown_running(&self, running: RunningGraph, reactor_name: &str) {
        // Capture graph names for health-metric "stopped" emission. Use the
        // endpoint-registry keys (which include the reactor's own name and
        // back-compat graph aliases) so every graph the reactor served sees
        // a stop signal in the gauge.
        let graph_labels: Vec<String> = running.endpoint_registry_keys.clone();

        let _ = running.shutdown_tx.send(true);
        let _ =
            tokio::time::timeout(std::time::Duration::from_secs(5), running.reactor_handle).await;
        for label in &graph_labels {
            emit_component_health(label, "reactor", "stopped");
        }

        for (acc_name, handle) in running.accumulator_handles {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
            for label in &graph_labels {
                emit_component_health(label, &acc_name, "stopped");
            }
            self.registry
                .deregister_accumulator(&running.owner, &acc_name)
                .await;
        }

        // Deregister every endpoint-registry key the reactor was registered
        // under (its own name + any back-compat aliases for bundled-form
        // callers). CLOACINA-T-0921: owner-scoped, so unloading this package
        // never tears down another tenant's/package's same-named endpoint.
        for key in &running.endpoint_registry_keys {
            self.registry.deregister_reactor(&running.owner, key).await;
        }

        info!(reactor = %reactor_name, "reactor unloaded");
    }

    /// Stops the reactors that this replica no longer owns (CLOACINA-A-0012
    /// amendment 1).
    ///
    /// Gives the reactors that it stopped. That can be fewer than asked: a
    /// usual unload can remove a reactor between the liveness check and this
    /// call.
    ///
    /// **It does not use the subscriber guard of `unload_reactor`, on
    /// purpose.** That guard prevents the loss of a reactor under a graph
    /// that still declares it as its upstream. That is correct for an unload
    /// by an operator, but wrong here.
    ///
    /// After the loss of the lock, another
    /// replica can already run this reactor. A refusal because of a
    /// subscriber leaves two live copies that process the same stream. A new
    /// claim recovers a stopped reactor. Nothing recovers events processed
    /// twice with no sign.
    pub async fn halt_unowned_reactors(
        &self,
        lost: &[crate::reactor::ownership::ReactorId],
    ) -> Vec<crate::reactor::ownership::ReactorId> {
        let mut stopped = Vec::new();
        for id in lost {
            let key: crate::TenantKey = id.into();
            let running = {
                let mut reactors = self.reactors.write().await;
                reactors.remove(&key)
            };
            match running {
                Some(running) => {
                    tracing::warn!(
                        reactor = %key,
                        "ownership lost — halting reactor locally; another replica may own it"
                    );
                    self.teardown_running(running, &key.name).await;
                    stopped.push(id.clone());
                }
                None => {
                    // Not an error: it may have been unloaded normally between
                    // the check and here. Logged so a puzzling "lost ownership
                    // but nothing stopped" is explicable rather than silent.
                    tracing::debug!(
                        reactor = %key,
                        "ownership lost for a reactor that is no longer loaded here"
                    );
                }
            }
        }
        stopped
    }

    /// Unbinds the graph from its reactor. If it was the last subscriber, it
    /// also stops the reactor. This keeps the callers with one reactor for each
    /// graph: one `unload_graph(name)` removes all that the matching
    /// `load_graph` brought in. For reactors with a life of their own, use
    /// [`unbind_graph_from_reactor`](Self::unbind_graph_from_reactor) and
    /// [`unload_reactor`](Self::unload_reactor).
    pub async fn unload_graph(&self, name: &str, scope: TenantScope<'_>) -> Result<(), String> {
        let reactor_key = self.unbind_graph_from_reactor(name, scope).await?;

        // If subscribers are now empty, tear down the reactor for back-compat
        // with bundled-form callers.
        let now_empty = {
            let reactors = self.reactors.read().await;
            match reactors.get(&reactor_key) {
                Some(running) => running.subscribers.read().await.is_empty(),
                None => false,
            }
        };
        if now_empty {
            // Address the reactor in ITS own scope — a tenant graph bound to
            // an untenanted upstream must still resolve back to that exact
            // entry, not to a same-named one in the caller's tenant.
            self.unload_reactor(
                &reactor_key.name,
                TenantScope::of(reactor_key.tenant_id.as_deref()),
            )
            .await?;
        }
        info!(graph = %name, reactor = %reactor_key, "computation graph unloaded");
        Ok(())
    }

    /// The accumulator names of a loaded reactor, in the order of the
    /// declaration. `None` when no reactor of the name runs. The reconciler uses
    /// it to check a subscriber of another package against the contract of
    /// the upstream reactor, before it calls [`load_graph`](Self::load_graph).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn reactor_accumulator_names(
        &self,
        reactor_name: &str,
        scope: TenantScope<'_>,
    ) -> Option<Vec<String>> {
        let reactors = self.reactors.read().await;
        let key = resolve_tenant_key(&*reactors, scope, reactor_name).ok()?;
        reactors.get(&key).map(|running| {
            running
                .accumulator_handles
                .iter()
                .map(|(n, _)| n.clone())
                .collect()
        })
    }

    /// Lists all loaded computation graphs with their status, one entry for
    /// each graph. Graphs that share a reactor each show the running state of
    /// that reactor.
    pub async fn list_graphs(&self) -> Vec<GraphStatus> {
        let g2r = self.graph_to_reactor.read().await;
        let reactors = self.reactors.read().await;
        let topologies = self.graph_topologies.read().await;
        g2r.iter()
            .filter_map(|(graph_key, reactor_key)| {
                reactors.get(reactor_key).map(|running| GraphStatus {
                    name: graph_key.name.clone(),
                    accumulators: running
                        .accumulator_handles
                        .iter()
                        .map(|(n, _)| n.clone())
                        .collect(),
                    paused: running.reactor_shared.is_paused(),
                    running: !running.reactor_handle.is_finished(),
                    health: running
                        .reactor_health_rx
                        .as_ref()
                        .map(|rx| rx.borrow().clone()),
                    // CLOACINA-T-0924: the key is now the authority on tenancy —
                    // it is what isolation is enforced on. (It matches the
                    // declaration's `tenant_id`, which set it at load.)
                    tenant_id: graph_key.tenant_id.clone(),
                    topology: topologies.get(graph_key).cloned(),
                    reactor: running.declaration.reactor_name.clone(),
                    reaction_mode: match running.declaration.reactor.criteria {
                        ReactionMode::WhenAny => "when_any".to_string(),
                        ReactionMode::WhenAll => "when_all".to_string(),
                    },
                    input_strategy: match running.declaration.reactor.strategy {
                        InputStrategy::Latest => "latest".to_string(),
                        InputStrategy::Sequential => "sequential".to_string(),
                    },
                    fires: running.reactor_shared.stats().0,
                    last_fire_unix_ms: running.reactor_shared.stats().1,
                })
            })
            .collect()
    }

    /// Lists all loaded reactors with their status, one entry for each reactor
    /// of the `reactors` map. The list **includes reactors with no graph**.
    /// `list_graphs` leaves them out, because it reads `graph_to_reactor`.
    /// `bound_graphs` comes from the reverse lookup of that map.
    pub async fn list_reactors(&self) -> Vec<ReactorStatus> {
        let reactors = self.reactors.read().await;
        let g2r = self.graph_to_reactor.read().await;
        reactors
            .iter()
            .map(|(reactor_key, running)| {
                let bound_graphs: Vec<String> = g2r
                    .iter()
                    .filter(|(_, r)| *r == reactor_key)
                    .map(|(g, _)| g.name.clone())
                    .collect();
                let (fires, last_fire_unix_ms) = running.reactor_shared.stats();
                ReactorStatus {
                    name: reactor_key.name.clone(),
                    accumulators: running
                        .accumulator_handles
                        .iter()
                        .map(|(n, _)| n.clone())
                        .collect(),
                    reaction_mode: match running.declaration.reactor.criteria {
                        ReactionMode::WhenAny => "when_any".to_string(),
                        ReactionMode::WhenAll => "when_all".to_string(),
                    },
                    input_strategy: match running.declaration.reactor.strategy {
                        InputStrategy::Latest => "latest".to_string(),
                        InputStrategy::Sequential => "sequential".to_string(),
                    },
                    bound_graphs,
                    paused: running.reactor_shared.is_paused(),
                    running: !running.reactor_handle.is_finished(),
                    health: running
                        .reactor_health_rx
                        .as_ref()
                        .map(|rx| rx.borrow().clone()),
                    // CLOACINA-T-0924: tenancy comes from the key.
                    tenant_id: reactor_key.tenant_id.clone(),
                    fires,
                    last_fire_unix_ms,
                }
            })
            .collect()
    }

    /// Looks for crashed tasks in all graphs and restarts them.
    ///
    /// A crashed accumulator restarts alone, and the reactor continues. A
    /// crashed reactor restarts the full graph. A failure count with an
    /// exponential backoff prevents a restart loop with no end.
    ///
    /// It runs in three phases. Phase 1 finds the crashes and counts the
    /// failures, under the write lock of the reactors. Phase 2 writes the
    /// recovery event and sleeps for the backoff, with the lock RELEASED. So
    /// the readers (`list_graphs`, `/v1/health/graphs`, package loads) still
    /// answer in a storm of restarts. Phase 3 takes the lock again for each
    /// restart, and checks that the component is still down before it acts.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    // Cognitive complexity 49 (limit 25): CLOACINA-T-1549 splits this function.
    #[allow(clippy::cognitive_complexity)]
    pub(crate) async fn check_and_restart_failed(&self) -> usize {
        let mut restarted = 0;
        let now = std::time::Instant::now();

        // Phase 1 — under the write lock: reset success bookkeeping, detect
        // crashed components, take their dead handles, and collect a restart
        // plan. NO sleeps and NO DB writes happen while the lock is held.
        let plans: Vec<PlannedRestart> = {
            let mut graphs = self.reactors.write().await;
            let mut plans = Vec::new();

            for (reactor_key, running) in graphs.iter_mut() {
                // Metric/log labels stay bare names (CLOACINA-T-0924 keeps the
                // `cloacina_component_health` label vocabulary unchanged); the
                // restart plan carries the full key so phase 3 re-finds the
                // exact entry.
                let graph_name = reactor_key.name.as_str();
                // Reset failure counts for components that have been running successfully
                let success_threshold = std::time::Duration::from_secs(SUCCESS_RESET_SECS);
                let names_to_reset: Vec<String> = running
                    .last_success
                    .iter()
                    .filter(|(_, ts)| now.duration_since(**ts) >= success_threshold)
                    .map(|(name, _)| name.clone())
                    .collect();
                for name in names_to_reset {
                    running.failure_counts.remove(&name);
                    running.last_success.remove(&name);
                }

                // Check reactor
                if running.reactor_handle.is_finished() {
                    let component_key = format!("{}::reactor", graph_name);
                    let failures = running
                        .failure_counts
                        .entry(component_key.clone())
                        .or_insert(0);
                    *failures += 1;

                    // Take ownership of the finished handle so phase 2 can
                    // inspect the JoinError (panic vs ordinary exit) without
                    // blocking. The dummy stays in place until the phase-3
                    // restart swaps in the re-spawned reactor.
                    let dead =
                        std::mem::replace(&mut running.reactor_handle, tokio::spawn(async {}));

                    if *failures > MAX_RECOVERY_ATTEMPTS {
                        error!(
                            graph = %graph_name,
                            failures = *failures,
                            "reactor permanently failed — circuit breaker open"
                        );
                        emit_component_health(graph_name, "reactor", "crashed");
                        drop(dead);
                        continue;
                    }

                    let backoff_secs =
                        (BACKOFF_BASE_SECS * 2u64.pow(*failures - 1)).min(BACKOFF_MAX_SECS);
                    warn!(
                        graph = %graph_name,
                        attempt = *failures,
                        backoff_secs = backoff_secs,
                        "reactor crashed, restarting (full graph restart)"
                    );

                    plans.push(PlannedRestart::Reactor {
                        reactor_key: reactor_key.clone(),
                        component_key,
                        attempt: *failures,
                        backoff_secs,
                        dead,
                    });
                } else {
                    // Check individual accumulators — plan in-place restarts.
                    // Circuit-broken accumulators are dropped (abandoned)
                    // right here; crashed-but-recoverable ones get a dummy
                    // swapped into their slot and a plan entry.
                    let mut idx = 0;
                    while idx < running.accumulator_handles.len() {
                        if !running.accumulator_handles[idx].1.is_finished() {
                            idx += 1;
                            continue;
                        }
                        let acc_name = running.accumulator_handles[idx].0.clone();
                        let acc_key = format!("{}::{}", graph_name, acc_name);
                        let failures = running.failure_counts.entry(acc_key.clone()).or_insert(0);
                        *failures += 1;

                        if *failures > MAX_RECOVERY_ATTEMPTS {
                            error!(
                                graph = %graph_name,
                                accumulator = %acc_name,
                                failures = *failures,
                                "accumulator permanently failed — circuit breaker open"
                            );
                            emit_component_health(graph_name, &acc_name, "crashed");
                            // Remove the slot — accumulator is abandoned.
                            running.accumulator_handles.remove(idx);
                            continue;
                        }

                        let backoff_secs =
                            (BACKOFF_BASE_SECS * 2u64.pow(*failures - 1)).min(BACKOFF_MAX_SECS);
                        warn!(
                            graph = %graph_name,
                            accumulator = %acc_name,
                            attempt = *failures,
                            backoff_secs = backoff_secs,
                            "accumulator crashed, restarting individually"
                        );

                        // Take the finished handle; the dummy stays in the
                        // slot until the phase-3 respawn replaces it.
                        let dead = std::mem::replace(
                            &mut running.accumulator_handles[idx].1,
                            tokio::spawn(async {}),
                        );
                        plans.push(PlannedRestart::Accumulator {
                            reactor_key: reactor_key.clone(),
                            acc_name,
                            component_key: acc_key,
                            attempt: *failures,
                            backoff_secs,
                            dead,
                        });
                        idx += 1;
                    }
                }
            }

            plans
        };

        // Phases 2 and 3 — the reactors lock is NOT held here. Record the
        // recovery event and sleep out the backoff unlocked (serial, matching
        // the pre-T-0915 pacing), then re-acquire the lock per restart and
        // re-validate before acting.
        for plan in plans {
            match plan {
                PlannedRestart::Reactor {
                    reactor_key,
                    component_key,
                    attempt,
                    backoff_secs,
                    dead,
                } => {
                    // Non-blocking: the handle already finished in phase 1.
                    let reason = classify_join_result(dead.await);
                    self.record_recovery_event(
                        reactor_key.tenant_id.as_deref(),
                        &component_key,
                        attempt,
                        backoff_secs,
                    )
                    .await;
                    tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
                    if self
                        .restart_reactor_after_backoff(&reactor_key, reason, now)
                        .await
                    {
                        restarted += 1;
                    }
                }
                PlannedRestart::Accumulator {
                    reactor_key,
                    acc_name,
                    component_key,
                    attempt,
                    backoff_secs,
                    dead,
                } => {
                    let reason = classify_join_result(dead.await);
                    self.record_recovery_event(
                        reactor_key.tenant_id.as_deref(),
                        &component_key,
                        attempt,
                        backoff_secs,
                    )
                    .await;
                    tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
                    if self
                        .restart_accumulator_after_backoff(&reactor_key, &acc_name, reason, now)
                        .await
                    {
                        restarted += 1;
                    }
                }
            }
        }

        restarted
    }

    /// Phase 3 of [`check_and_restart_failed`]: after the backoff with no
    /// lock, take the write lock again and restart the full graph.
    ///
    /// It checks again before it acts. While the lock was free, another path
    /// can unload the reactor. Or it can put a live task in its place (for
    /// example, an unload and a new load). Gives whether a restart occurred.
    // Cognitive complexity 55 (limit 25): CLOACINA-T-1549 splits this function.
    #[allow(clippy::cognitive_complexity)]
    async fn restart_reactor_after_backoff(
        &self,
        reactor_key: &TenantKey,
        reason: &'static str,
        now: std::time::Instant,
    ) -> bool {
        // Labels/log fields stay bare names; the lookup uses the full key.
        let reactor_name = reactor_key.name.as_str();
        // CLOACINA-T-1080: opened before the lock is taken.
        let state_dal = self.state_store_for(reactor_key.tenant_id.as_deref()).await;
        let mut graphs = self.reactors.write().await;
        let Some(running) = graphs.get_mut(reactor_key) else {
            info!(
                graph = %reactor_name,
                "reactor unloaded during restart backoff — skipping restart"
            );
            return false;
        };
        // Phase 1 swapped a finished dummy into `reactor_handle`. A live
        // (unfinished) handle means another path already brought a reactor
        // up under this name — don't stomp it.
        if !running.reactor_handle.is_finished() {
            info!(
                graph = %reactor_name,
                "reactor already replaced during restart backoff — skipping restart"
            );
            return false;
        }

        // Full graph restart: new channels, re-spawn everything
        let (shutdown_tx, shutdown_rx) = shutdown_signal();
        let stored_shutdown_rx = shutdown_rx.clone();
        let (boundary_tx, boundary_rx) = mpsc::channel(256);
        let stored_boundary_tx = boundary_tx.clone();

        let expected_sources: Vec<SourceName> = running
            .declaration
            .accumulators
            .iter()
            .map(|a| SourceName::new(&a.name))
            .collect();

        // CLOACINA-T-0921: re-register under the identity claimed at load.
        let owner = running.owner.clone();

        let mut new_acc_handles = Vec::new();
        let mut restart_acc_health_rxs: Vec<(
            String,
            watch::Receiver<crate::accumulator::AccumulatorHealth>,
        )> = Vec::new();
        for acc_decl in &running.declaration.accumulators {
            let (health_tx, health_rx) = health_channel();
            restart_acc_health_rxs.push((acc_decl.name.clone(), health_rx.clone()));
            let freshness = crate::accumulator::FreshnessHandle::new();
            let spawn_config = AccumulatorSpawnConfig {
                dal: state_dal.clone(),
                health_tx: Some(health_tx),
                graph_name: reactor_name.to_string(),
                freshness: freshness.clone(),
                value_max_bytes: self.limits.value_max_bytes,
            };
            let (socket_tx, handle) = acc_decl.factory.spawn(
                acc_decl.name.clone(),
                boundary_tx.clone(),
                shutdown_rx.clone(),
                spawn_config,
            );
            // CLOACINA-T-0921: the restart re-registers under the SAME owner it
            // claimed at load, so this always matches and never conflicts.
            if let Err(e) = self
                .registry
                .register_accumulator(&owner, acc_decl.name.clone(), socket_tx)
                .await
            {
                warn!(
                    graph = %reactor_name,
                    accumulator = %acc_decl.name,
                    error = %e,
                    "accumulator re-registration rejected on restart"
                );
            }
            self.registry
                .register_accumulator_health(&owner, acc_decl.name.clone(), health_rx)
                .await;
            self.registry
                .register_accumulator_freshness(&owner, acc_decl.name.clone(), freshness)
                .await;
            // COLLIERY-I-0127 follow-up: re-register discoverability meta
            // on the restart path too (graph + tenant).
            self.registry
                .register_accumulator_meta(
                    &owner,
                    acc_decl.name.clone(),
                    crate::reactor::endpoints::AccumulatorDescriptor {
                        reactor: reactor_name.to_string(),
                        tenant_id: running.declaration.tenant_id.clone(),
                    },
                )
                .await;
            new_acc_handles.push((acc_decl.name.clone(), handle));
        }

        let (manual_tx, manual_rx) = mpsc::channel(64);
        let (reactor_health_tx, reactor_health_rx) = reactor_health_channel();
        // Reuse the same subscriber map across restart so subscribers
        // bound mid-life don't get dropped when the reactor restarts.
        let restart_dispatcher =
            make_subscriber_dispatcher(reactor_name.to_string(), running.subscribers.clone());
        let mut reactor = ReactorRuntime::new(
            restart_dispatcher,
            running.declaration.reactor.criteria,
            running.declaration.reactor.strategy.clone(),
            boundary_rx,
            manual_rx,
            shutdown_rx,
        )
        .with_graph_name(reactor_name.to_string())
        .with_health(reactor_health_tx)
        .with_expected_sources(expected_sources)
        .with_criteria_sources(running.criteria_sources.clone())
        .with_accumulator_health(restart_acc_health_rxs)
        .with_tenant_id(running.declaration.tenant_id.clone())
        .with_firing_tenant(self.firing_tenant_for(&running.declaration.tenant_id))
        .with_queue_limit(self.limits.queue_max_bytes);
        // CLOACINA-T-0830: re-install the reactor-constructor decider on
        // restart. The decider was resolved once at load and is shared
        // (`Arc<dyn ReactorFireDecider>`, `Send + Sync`), so the restart
        // reuses it rather than re-loading the WASM component.
        if let Some(ref ev) = running.evaluator {
            reactor = reactor.with_evaluator(ev.clone());
        }
        if let Some(ref dal) = state_dal {
            reactor = reactor.with_state_store(dal.clone());
        }
        let reactor_shared = reactor.handle();
        let reactor_handle = tokio::spawn(reactor.run());

        // Re-register every endpoint-registry key the reactor was
        // originally registered under (its own name + any back-compat
        // aliases for bundled-form callers; CLOACINA-T-0545 M1 stores these
        // explicitly on RunningGraph instead of recovering from
        // declaration.name).
        for key in &running.endpoint_registry_keys {
            if let Err(e) = self
                .registry
                .register_reactor(
                    &owner,
                    key.clone(),
                    manual_tx.clone(),
                    reactor_shared.clone(),
                )
                .await
            {
                warn!(
                    graph = %reactor_name,
                    key = %key,
                    error = %e,
                    "reactor re-registration rejected on restart"
                );
            }
        }

        // Re-set auth policies after restart
        let restart_acc_policy = match &running.declaration.tenant_id {
            Some(tid) => AccumulatorAuthPolicy::for_tenant(tid),
            None => AccumulatorAuthPolicy::allow_all(),
        };
        let restart_reactor_policy = match &running.declaration.tenant_id {
            Some(tid) => ReactorAuthPolicy::for_tenant(tid),
            None => ReactorAuthPolicy::allow_all(),
        };
        for acc_decl in &running.declaration.accumulators {
            self.registry
                .set_accumulator_policy(&owner, acc_decl.name.clone(), restart_acc_policy.clone())
                .await;
        }
        for key in &running.endpoint_registry_keys {
            self.registry
                .set_reactor_policy(&owner, key.clone(), restart_reactor_policy.clone())
                .await;
        }

        running.shutdown_tx = shutdown_tx;
        running.shutdown_rx = stored_shutdown_rx;
        running.boundary_tx = stored_boundary_tx;
        running.accumulator_handles = new_acc_handles;
        running.reactor_handle = reactor_handle;
        running.reactor_shared = reactor_shared;
        running.reactor_health_rx = Some(reactor_health_rx);
        running
            .last_success
            .insert(format!("{}::reactor", reactor_name), now);

        metrics::counter!(
            "cloacina_supervisor_restarts_total",
            "graph" => reactor_name.to_string(),
            "component" => "reactor",
            "reason" => reason,
        )
        .increment(1);
        emit_component_health(reactor_name, "reactor", "starting");
        info!(graph = %reactor_name, "reactor restarted successfully");
        true
    }

    /// Phase 3 of [`check_and_restart_failed`]: after the backoff with no
    /// lock, take the write lock again and start one accumulator again.
    ///
    /// It checks again before it acts. While the lock was free, another path
    /// can unload the graph, or a restart of the full graph can replace the
    /// slot. Gives whether a restart occurred.
    // Cognitive complexity 44 (limit 25): CLOACINA-T-1549 splits this function.
    #[allow(clippy::cognitive_complexity)]
    async fn restart_accumulator_after_backoff(
        &self,
        reactor_key: &TenantKey,
        acc_name: &str,
        reason: &'static str,
        now: std::time::Instant,
    ) -> bool {
        let reactor_name = reactor_key.name.as_str();
        // CLOACINA-T-1080: opened before the lock is taken.
        let state_dal = self.state_store_for(reactor_key.tenant_id.as_deref()).await;
        let mut graphs = self.reactors.write().await;
        let Some(running) = graphs.get_mut(reactor_key) else {
            info!(
                graph = %reactor_name,
                accumulator = %acc_name,
                "graph unloaded during restart backoff — skipping accumulator restart"
            );
            return false;
        };
        // Phase 1 left a finished dummy in this slot. A missing slot or a
        // live handle means another path (unload, full-graph restart)
        // already handled it — don't stomp.
        let Some(slot) = running
            .accumulator_handles
            .iter()
            .position(|(n, h)| n.as_str() == acc_name && h.is_finished())
        else {
            info!(
                graph = %reactor_name,
                accumulator = %acc_name,
                "accumulator replaced or removed during restart backoff — skipping restart"
            );
            return false;
        };

        // Find the declaration for this accumulator
        let Some(factory) = running
            .declaration
            .accumulators
            .iter()
            .find(|d| d.name == acc_name)
            .map(|d| d.factory.clone())
        else {
            error!(
                graph = %reactor_name,
                accumulator = %acc_name,
                "cannot restart: declaration not found"
            );
            running.accumulator_handles.remove(slot);
            return false;
        };

        // Re-spawn with the CURRENT boundary_tx and shutdown_rx — the
        // re-validation above guarantees the slot is still the dead one,
        // and reading the live fields keeps the respawn wired to whatever
        // channels the graph has now.
        let (health_tx, health_rx) = health_channel();
        let freshness = crate::accumulator::FreshnessHandle::new();
        let spawn_config = AccumulatorSpawnConfig {
            dal: state_dal,
            health_tx: Some(health_tx),
            graph_name: reactor_name.to_string(),
            freshness: freshness.clone(),
            value_max_bytes: self.limits.value_max_bytes,
        };
        let (socket_tx, new_handle) = factory.spawn(
            acc_name.to_string(),
            running.boundary_tx.clone(),
            running.shutdown_rx.clone(),
            spawn_config,
        );

        // Re-register socket, health, and auth policy in endpoint registry
        // under the identity claimed at load (CLOACINA-T-0921).
        let owner = running.owner.clone();
        if let Err(e) = self
            .registry
            .register_accumulator(&owner, acc_name.to_string(), socket_tx)
            .await
        {
            warn!(
                graph = %reactor_name,
                accumulator = %acc_name,
                error = %e,
                "accumulator re-registration rejected on individual restart"
            );
        }
        self.registry
            .register_accumulator_health(&owner, acc_name.to_string(), health_rx)
            .await;
        self.registry
            .register_accumulator_freshness(&owner, acc_name.to_string(), freshness)
            .await;
        let ind_acc_policy = match &running.declaration.tenant_id {
            Some(tid) => AccumulatorAuthPolicy::for_tenant(tid),
            None => AccumulatorAuthPolicy::allow_all(),
        };
        self.registry
            .set_accumulator_policy(&owner, acc_name.to_string(), ind_acc_policy)
            .await;

        running
            .last_success
            .insert(format!("{}::{}", reactor_name, acc_name), now);
        running.accumulator_handles[slot].1 = new_handle;
        metrics::counter!(
            "cloacina_supervisor_restarts_total",
            "graph" => reactor_name.to_string(),
            "component" => acc_name.to_string(),
            "reason" => reason,
        )
        .increment(1);
        emit_component_health(reactor_name, acc_name, "starting");

        info!(
            graph = %reactor_name,
            accumulator = %acc_name,
            "accumulator restarted individually"
        );

        // Mark accumulators that are still running as successful
        for (name, _) in &running.accumulator_handles {
            let key = format!("{}::{}", reactor_name, name);
            running.last_success.entry(key).or_insert(now);
        }
        true
    }

    /// Starts a supervision loop in the background, which looks for crashed
    /// tasks.
    ///
    /// Gives the `JoinHandle` of the supervision task.
    pub fn start_supervision(
        self: &Arc<Self>,
        mut shutdown_rx: watch::Receiver<bool>,
        check_interval: std::time::Duration,
    ) -> JoinHandle<()> {
        let scheduler = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(check_interval);
            interval.tick().await; // skip first immediate tick

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let restarted = scheduler.check_and_restart_failed().await;
                        if restarted > 0 {
                            info!("supervision check: restarted {} tasks", restarted);
                        }
                        scheduler.emit_health_metrics().await;
                    }
                    _ = shutdown_rx.changed() => {
                        tracing::debug!("supervision loop shutting down");
                        break;
                    }
                }
            }
        })
    }

    /// Starts the supervision loop of this scheduler, once (CLOACINA-T-1227):
    /// the loop of [`Self::start_supervision`], with its backoff. While a loop
    /// runs, a second call does nothing and gives `false`. The loop stops when
    /// [`Self::shutdown_all`] runs. A call after that starts a new loop.
    pub fn ensure_supervision(self: &Arc<Self>, check_interval: std::time::Duration) -> bool {
        let mut slot = self.supervision.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|l| !l.handle.is_finished()) {
            return false;
        }
        let (stop, stop_rx) = watch::channel(false);
        let handle = self.start_supervision(stop_rx, check_interval);
        *slot = Some(SupervisionLoop { stop, handle });
        true
    }

    /// Stops the loop that [`Self::ensure_supervision`] started, if one runs.
    fn stop_supervision(&self) {
        let running = self
            .supervision
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(running) = running {
            let _ = running.stop.send(true);
        }
    }

    /// Sets the current `cloacina_component_health` gauge of the reactor and
    /// the accumulators of each loaded graph.
    ///
    /// The values come from the watch channels (`ReactorHealth`,
    /// `AccumulatorHealth`), mapped to the `state` label values with
    /// `as_state_label()`. The supervision loop calls it once on each tick.
    /// So the gauge follows the health, with no metric call at each place
    /// that writes the health.
    pub async fn emit_health_metrics(&self) {
        let reactors = self.reactors.read().await;
        for (reactor_key, running) in reactors.iter() {
            let graph_labels = if running.endpoint_registry_keys.is_empty() {
                vec![reactor_key.name.clone()]
            } else {
                running.endpoint_registry_keys.clone()
            };

            let reactor_state = running
                .reactor_health_rx
                .as_ref()
                .map(|rx| rx.borrow().as_state_label())
                .unwrap_or("healthy");
            for label in &graph_labels {
                emit_component_health(label, "reactor", reactor_state);
            }

            for (acc_name, _) in &running.accumulator_handles {
                let acc_state = self
                    .registry
                    .get_accumulator_health(
                        acc_name,
                        crate::reactor::endpoints::EndpointScope::of(
                            running.owner.tenant_id.as_deref(),
                        ),
                    )
                    .await
                    .map(|h| h.as_state_label())
                    .unwrap_or("healthy");
                for label in &graph_labels {
                    emit_component_health(label, acc_name, acc_state);
                }
            }
        }
    }

    /// Records a recovery event in the DAL. A failure goes to the log, and the
    /// call goes on.
    async fn record_recovery_event(
        &self,
        tenant: Option<&str>,
        component: &str,
        attempt: u32,
        backoff_secs: u64,
    ) {
        // CLOACINA-T-1080: in the schema of the graph's tenant.
        let dal = match self.state_dal_for(tenant).await {
            Some(d) => d,
            None => return,
        };
        use crate::database::universal_types::UniversalUuid;
        use crate::models::recovery_event::NewRecoveryEvent;
        // `recovery_events.details` carries a CHECK (details::json IS NOT NULL)
        // in the postgres DDL — details MUST be valid JSON text. The previous
        // `component=…, attempt=…` plain string failed that check on every
        // graph-component restart (observed live in the CLOACINA-T-0907 kafka lane).
        let event = NewRecoveryEvent {
            workflow_execution_id: UniversalUuid::new_v4(),
            task_execution_id: None,
            recovery_type: "graph_component_restart".to_string(),
            details: Some(
                serde_json::json!({
                    "component": component,
                    "attempt": attempt,
                    "backoff_secs": backoff_secs,
                })
                .to_string(),
            ),
        };
        if let Err(e) = dal.recovery_event().create(event).await {
            warn!(component = %component, "failed to record recovery event: {}", e);
        }
    }

    /// Stops all graphs in order. The supervision loop stops first, so it does
    /// not restart a graph during its unload.
    pub async fn shutdown_all(&self) {
        self.stop_supervision();
        let graph_keys: Vec<TenantKey> = {
            let g2r = self.graph_to_reactor.read().await;
            g2r.keys().cloned().collect()
        };

        for key in graph_keys {
            // Address each graph in its OWN tenant scope so shutdown reaches
            // every tenant's graphs, not just the untenanted ones.
            if let Err(e) = self
                .unload_graph(&key.name, TenantScope::of(key.tenant_id.as_deref()))
                .await
            {
                warn!(graph = %key, error = %e, "failed to unload graph during shutdown");
            }
        }
    }
}

#[cfg(feature = "test-support")]
impl ComputationGraphScheduler {
    /// Loads a computation graph that holds a reactor declaration by value
    /// (the split form, from `#[computation_graph(trigger = reactor(T))]`).
    ///
    /// It starts a new reactor instance for this graph, with the criteria and
    /// the accumulators of `reactor`. It binds `graph_fn` as the fire
    /// callback.
    ///
    /// **Only tests use this API.** The `RegistryReconciler` does NOT call it.
    /// It calls `load_reactor`, then `bind_graph_to_reactor`, so each step
    /// names the reactor. This helper is for the integration tests of the
    /// split form in `crates/cloacina/tests/integration/computation_graph.rs`.
    ///
    /// The input strategy is [`InputStrategy::Latest`].
    pub async fn load_graph_split(
        &self,
        graph_name: String,
        graph_fn: CompiledGraphFn,
        reactor: &cloacina_computation_graph::ReactorRegistration,
        accumulators: Vec<AccumulatorDeclaration>,
        tenant_id: Option<String>,
    ) -> Result<(), String> {
        // Validate: every accumulator named in the reactor declaration must
        // have an `AccumulatorDeclaration` supplied.
        let supplied: std::collections::HashSet<&str> =
            accumulators.iter().map(|a| a.name.as_str()).collect();
        for name in &reactor.accumulator_names {
            if !supplied.contains(name.as_str()) {
                return Err(format!(
                    "reactor '{}' declares accumulator '{}' but no AccumulatorDeclaration was \
                     supplied for it",
                    reactor.name, name
                ));
            }
        }

        let decl = ComputationGraphDeclaration {
            name: graph_name,
            accumulators,
            reactor: ReactorDeclaration {
                criteria: reactor.reaction_mode,
                strategy: InputStrategy::Latest,
                graph_fn,
                // Split-form (`#[computation_graph(trigger = reactor(T))]`) does
                // not author WASM reactor constructors — native firing only.
                constructor: None,
            },
            tenant_id,
            // Split-form callers carry an explicit reactor identity. Multiple
            // graphs naming the same reactor here share one reactor instance
            // (CLOACINA-T-0544 fan-out).
            reactor_name: Some(reactor.name.clone()),
            topology: None,
        };

        self.load_graph(decl).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accumulator::{
        Accumulator, AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender,
        CheckpointHandle, accumulator_runtime,
    };
    use crate::computation_graph::types::{GraphResult, InputCache};
    use serde::{Deserialize, Serialize};
    use std::sync::atomic::{AtomicU32, Ordering};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct TestEvent {
        value: f64,
    }

    /// A simple passthrough accumulator for tests.
    struct TestAccumulatorFactory;

    impl AccumulatorFactory for TestAccumulatorFactory {
        fn spawn(
            &self,
            name: String,
            boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
            shutdown_rx: watch::Receiver<bool>,
            config: AccumulatorSpawnConfig,
        ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
            let (socket_tx, socket_rx) = mpsc::channel(64);

            struct Passthrough;

            #[async_trait::async_trait]
            impl Accumulator for Passthrough {
                type Output = TestEvent;
                fn process(&mut self, event: Vec<u8>) -> Option<TestEvent> {
                    serde_json::from_slice(&event).ok()
                }
            }

            let checkpoint = config
                .dal
                .map(|dal| CheckpointHandle::new(dal, config.graph_name.clone(), name.clone()));

            let sender = BoundarySender::with_freshness(
                boundary_tx,
                SourceName::new(&name),
                config.freshness.clone(),
            );
            let ctx = AccumulatorContext {
                output: sender,
                name: name.clone(),
                shutdown: shutdown_rx,
                checkpoint,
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

    /// CLOACINA-T-1227: one scheduler runs one supervision loop, however many
    /// runners start it. `shutdown_all` stops it.
    #[tokio::test]
    async fn ensure_supervision_starts_one_loop() {
        let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
        let interval = std::time::Duration::from_secs(60);
        assert!(scheduler.ensure_supervision(interval));
        assert!(!scheduler.ensure_supervision(interval));
        scheduler.shutdown_all().await;
        assert!(scheduler.supervision.lock().unwrap().is_none());
        assert!(scheduler.ensure_supervision(interval));
        scheduler.shutdown_all().await;
    }

    #[tokio::test]
    async fn test_load_graph_push_event_fires() {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        let fire_count = Arc::new(AtomicU32::new(0));
        let fire_count_inner = fire_count.clone();

        let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
            let fc = fire_count_inner.clone();
            Box::pin(async move {
                fc.fetch_add(1, Ordering::SeqCst);
                GraphResult::completed(vec![])
            })
        });

        let decl = ComputationGraphDeclaration {
            name: "test_graph".to_string(),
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

        // Push event via registry (simulating WebSocket push)
        let event = TestEvent { value: 42.0 };
        let bytes = serde_json::to_vec(&event).unwrap();
        registry
            .send_to_accumulator(
                "alpha",
                crate::reactor::endpoints::EndpointScope::untenanted(),
                bytes,
            )
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        assert_eq!(fire_count.load(Ordering::SeqCst), 1, "graph should fire");

        // List graphs
        let graphs = scheduler.list_graphs().await;
        assert_eq!(graphs.len(), 1);
        assert_eq!(graphs[0].name, "test_graph");
        assert!(!graphs[0].paused);

        scheduler.shutdown_all().await;
    }

    #[tokio::test]
    async fn test_unload_graph_deregisters() {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        let graph_fn: CompiledGraphFn =
            Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));

        let decl = ComputationGraphDeclaration {
            name: "test_graph".to_string(),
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

        // Verify registered
        assert_eq!(
            registry
                .accumulator_count(
                    "alpha",
                    crate::reactor::endpoints::EndpointScope::untenanted()
                )
                .await,
            1
        );
        assert!(
            registry
                .list_reactors()
                .await
                .contains(&"test_graph".to_string())
        );

        // Unload
        scheduler
            .unload_graph("test_graph", TenantScope::untenanted())
            .await
            .unwrap();

        // Verify deregistered
        assert_eq!(
            registry
                .accumulator_count(
                    "alpha",
                    crate::reactor::endpoints::EndpointScope::untenanted()
                )
                .await,
            0
        );
        assert!(registry.list_reactors().await.is_empty());
    }

    #[tokio::test]
    async fn test_duplicate_load_rejected() {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        let graph_fn: CompiledGraphFn =
            Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));

        let decl = ComputationGraphDeclaration {
            name: "dup".to_string(),
            accumulators: vec![],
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

        scheduler.load_graph(decl.clone()).await.unwrap();
        let err = scheduler.load_graph(decl).await.unwrap_err();
        assert!(err.contains("already loaded"));

        scheduler.shutdown_all().await;
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0924: tenant keying of reactors / graph_to_reactor / topologies
    // -----------------------------------------------------------------------

    fn nop_graph_fn() -> CompiledGraphFn {
        Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }))
    }

    fn tenant_decl(
        graph: &str,
        reactor: &str,
        tenant: Option<&str>,
    ) -> ComputationGraphDeclaration {
        ComputationGraphDeclaration {
            name: graph.to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: format!("{}_acc", graph),
                factory: Arc::new(TestAccumulatorFactory),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionMode::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn: nop_graph_fn(),
                constructor: None,
            },
            tenant_id: tenant.map(|t| t.to_string()),
            reactor_name: Some(reactor.to_string()),
            topology: Some(format!("{{\"graph\":\"{}\"}}", graph)),
        }
    }

    /// The inject edge redirects by ACCUMULATOR name, but the address is for
    /// each REACTOR. Only the declaration links them, and the scheduler has it
    /// only at load. So a lost claim must record the map from accumulator to
    /// reactor. Else a replica that is not the owner cannot find where to
    /// redirect, and each inject falls back to the outbox.
    #[tokio::test]
    async fn losing_a_claim_records_the_accumulator_to_reactor_mapping() {
        let registry = EndpointRegistry::new();
        let mut scheduler = ComputationGraphScheduler::new(registry.clone());
        scheduler.set_ownership(Arc::new(FakeOwnership {
            refuse_claim: std::sync::atomic::AtomicBool::new(true),
            ..Default::default()
        }));

        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .expect("load succeeds even when the claim is lost");

        let key = scheduler
            .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "pipeline_acc")
            .await
            .expect("the graph's accumulator must map to its foreign reactor");
        assert_eq!(key.name, "rx");
        assert_eq!(key.tenant_id.as_deref(), Some("acme"));

        // Unknown accumulators and other tenants stay unmapped — a typo must
        // NOT produce a redirect.
        assert!(
            scheduler
                .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "nope")
                .await
                .is_none()
        );
        assert!(
            scheduler
                .foreign_reactor_for_accumulator(TenantScope::tenant("globex"), "events")
                .await
                .is_none()
        );
        scheduler.shutdown_all().await;
    }

    /// THE TAKEOVER PATH. A live cluster did not have it. After a kill of the
    /// owner, no other replica claimed. A replica that lost a claim never
    /// tried again.
    ///
    /// A load that loses its claim keeps all its parts.
    /// When the lock of the owner releases, the watchdog tick claims and
    /// COMPLETES the stored load. The reactor runs, the skipped graph binds
    /// run again, and the foreign marks go.
    #[tokio::test]
    async fn watchdog_tick_takes_over_a_foreign_reactor_when_the_owner_releases() {
        use crate::reactor::ownership::OwnershipWatchdog;

        let registry = EndpointRegistry::new();
        let mut scheduler = ComputationGraphScheduler::new(registry.clone());
        let fake = Arc::new(FakeOwnership {
            refuse_claim: std::sync::atomic::AtomicBool::new(true),
            ..Default::default()
        });
        scheduler.set_ownership(fake.clone());

        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .expect("claim-lost load still succeeds");
        assert!(scheduler.reactors.read().await.is_empty(), "not started");
        assert!(
            scheduler
                .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "pipeline_acc")
                .await
                .is_some()
        );

        // Owner still alive: the tick must NOT take over.
        let mut wd = OwnershipWatchdog::new(3);
        scheduler.ownership_watchdog_tick(&mut wd).await;
        assert!(
            scheduler.reactors.read().await.is_empty(),
            "takeover must not happen while the owner holds the lock"
        );

        // Owner dies: its lock releases (the fake starts admitting claims).
        fake.refuse_claim
            .store(false, std::sync::atomic::Ordering::SeqCst);
        scheduler.ownership_watchdog_tick(&mut wd).await;

        assert_eq!(
            scheduler.reactors.read().await.len(),
            1,
            "the survivor must claim and START the reactor"
        );
        assert!(
            scheduler
                .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "pipeline_acc")
                .await
                .is_none(),
            "taken-over accumulators must stop redirecting away from this replica"
        );
        // The skipped graph bind was replayed: the graph resolves to the
        // reactor it declared.
        let graphs = scheduler.list_graphs().await;
        assert!(
            graphs.iter().any(|g| g.name == "pipeline"),
            "the pending graph bind must be replayed on takeover: {graphs:?}"
        );
        scheduler.shutdown_all().await;
    }

    /// A replica that does not win the claim must NOT start the reactor. The
    /// design needs one writer for each reactor. But the load itself must
    /// still succeed, because the package is here.
    #[tokio::test]
    async fn load_does_not_start_a_reactor_owned_by_another_replica() {
        let registry = EndpointRegistry::new();
        let mut scheduler = ComputationGraphScheduler::new(registry.clone());
        scheduler.set_ownership(Arc::new(FakeOwnership {
            refuse_claim: std::sync::atomic::AtomicBool::new(true),
            ..Default::default()
        }));

        let loaded = scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await;

        assert!(
            loaded.is_ok(),
            "losing the claim is normal operation, not a load failure: {loaded:?}"
        );
        assert!(
            scheduler.reactors.read().await.is_empty(),
            "a reactor owned elsewhere must not run here"
        );
        scheduler.shutdown_all().await;
    }

    /// A won claim behaves as before.
    #[tokio::test]
    async fn load_starts_the_reactor_when_the_claim_is_won() {
        let registry = EndpointRegistry::new();
        let mut scheduler = ComputationGraphScheduler::new(registry.clone());
        scheduler.set_ownership(Arc::new(FakeOwnership::default()));

        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .expect("claim won → reactor should start");
        assert_eq!(scheduler.reactors.read().await.len(), 1);
        scheduler.shutdown_all().await;
    }

    /// A [`ReactorOwnership`] that a test controls, to run the paths of a lost
    /// claim in a known way. A test cannot cause the real failures (a dropped
    /// connection, a taken lock, a check that cannot run) on a live database
    /// when it wants. That is why they need a fake.
    #[derive(Default)]
    struct FakeOwnership {
        owned: std::sync::Mutex<Vec<crate::reactor::ownership::ReactorId>>,
        next_check: std::sync::Mutex<Option<crate::reactor::ownership::OwnershipCheck>>,
        refuse_claim: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl crate::reactor::ownership::ReactorOwnership for FakeOwnership {
        async fn claim(&self, id: &crate::reactor::ownership::ReactorId) -> Result<bool, String> {
            if self.refuse_claim.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(false);
            }
            self.owned.lock().unwrap().push(id.clone());
            Ok(true)
        }
        async fn release(&self, id: &crate::reactor::ownership::ReactorId) -> Result<(), String> {
            self.owned.lock().unwrap().retain(|o| o != id);
            Ok(())
        }
        async fn verify(&self) -> crate::reactor::ownership::OwnershipCheck {
            self.next_check
                .lock()
                .unwrap()
                .clone()
                .unwrap_or(crate::reactor::ownership::OwnershipCheck::AllHeld)
        }
        async fn believed_owned(&self) -> Vec<crate::reactor::ownership::ReactorId> {
            self.owned.lock().unwrap().clone()
        }
    }

    /// With no owner of reactors (embedded use, SQLite), the watchdog must do
    /// nothing. CLOACINA-A-0012 requires those deployments to stay the same. A
    /// tick that stopped anything here breaks each current user.
    #[tokio::test]
    async fn watchdog_tick_is_inert_without_ownership_coordination() {
        use crate::reactor::ownership::OwnershipWatchdog;

        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());
        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .expect("graph should load");

        assert!(!scheduler.has_ownership_coordination());
        let mut wd = OwnershipWatchdog::new(3);
        let halted = scheduler.ownership_watchdog_tick(&mut wd).await;

        assert!(halted.is_empty(), "no ownership installed → nothing halted");
        assert_eq!(
            scheduler.reactors.read().await.len(),
            1,
            "the reactor must still be running"
        );
        scheduler.shutdown_all().await;
    }

    /// A good check must not stop anything.
    #[tokio::test]
    async fn watchdog_tick_leaves_confirmed_reactors_running() {
        use crate::reactor::ownership::{OwnershipCheck, OwnershipWatchdog, ReactorId};

        let registry = EndpointRegistry::new();
        let mut scheduler = ComputationGraphScheduler::new(registry.clone());
        let fake = Arc::new(FakeOwnership::default());
        fake.owned
            .lock()
            .unwrap()
            .push(ReactorId::new(Some("acme"), "rx"));
        *fake.next_check.lock().unwrap() = Some(OwnershipCheck::AllHeld);
        scheduler.set_ownership(fake);

        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .expect("graph should load");

        let mut wd = OwnershipWatchdog::new(3);
        assert!(scheduler.ownership_watchdog_tick(&mut wd).await.is_empty());
        assert_eq!(scheduler.reactors.read().await.len(), 1);
        scheduler.shutdown_all().await;
    }

    /// The full loss path: the check reports a lost lock, the watchdog says
    /// stop, and the reactor stops.
    #[tokio::test]
    async fn watchdog_tick_halts_a_reactor_whose_lock_was_lost() {
        use crate::reactor::ownership::{OwnershipCheck, OwnershipWatchdog, ReactorId};

        let registry = EndpointRegistry::new();
        let mut scheduler = ComputationGraphScheduler::new(registry.clone());
        let lost = ReactorId::new(Some("acme"), "rx");
        let fake = Arc::new(FakeOwnership::default());
        *fake.next_check.lock().unwrap() = Some(OwnershipCheck::Lost(vec![lost.clone()]));
        scheduler.set_ownership(fake);

        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .expect("graph should load");
        assert_eq!(scheduler.reactors.read().await.len(), 1);

        let mut wd = OwnershipWatchdog::new(3);
        let halted = scheduler.ownership_watchdog_tick(&mut wd).await;

        assert_eq!(halted, vec![lost], "the lost reactor must be halted");
        assert!(
            scheduler.reactors.read().await.is_empty(),
            "a reactor we no longer own must not keep running"
        );
        scheduler.shutdown_all().await;
    }

    /// Checks that fail for a long time must at last stop all. They must NOT
    /// stop on the first short error. Both parts are necessary. An early stop
    /// makes reactors stop and start. No stop leaves a replica that is cut off
    /// to process each event twice, for ever.
    #[tokio::test]
    async fn watchdog_tick_halts_everything_after_sustained_indeterminacy() {
        use crate::reactor::ownership::{OwnershipCheck, OwnershipWatchdog, ReactorId};

        let registry = EndpointRegistry::new();
        let mut scheduler = ComputationGraphScheduler::new(registry.clone());
        let fake = Arc::new(FakeOwnership::default());
        fake.owned
            .lock()
            .unwrap()
            .push(ReactorId::new(Some("acme"), "rx"));
        *fake.next_check.lock().unwrap() =
            Some(OwnershipCheck::Indeterminate("db unreachable".into()));
        scheduler.set_ownership(fake);

        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .expect("graph should load");

        let mut wd = OwnershipWatchdog::new(3);
        assert!(
            scheduler.ownership_watchdog_tick(&mut wd).await.is_empty(),
            "first unverifiable tick must be tolerated"
        );
        assert!(
            scheduler.ownership_watchdog_tick(&mut wd).await.is_empty(),
            "second unverifiable tick must be tolerated"
        );
        assert_eq!(
            scheduler.reactors.read().await.len(),
            1,
            "reactor still running while within tolerance"
        );

        let halted = scheduler.ownership_watchdog_tick(&mut wd).await;
        assert_eq!(halted.len(), 1, "threshold crossed → presume loss and halt");
        assert!(scheduler.reactors.read().await.is_empty());
        scheduler.shutdown_all().await;
    }

    /// A lost claim must stop the reactor, EVEN WHEN a subscriber still
    /// declares it as its upstream. `unload_reactor` refuses then, on purpose.
    /// The stop path must not refuse, else two replicas run the same reactor.
    #[tokio::test]
    async fn halt_unowned_stops_a_reactor_that_unload_would_refuse() {
        use crate::reactor::ownership::ReactorId;

        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());
        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .expect("graph should load");
        assert_eq!(scheduler.reactors.read().await.len(), 1);

        // Precondition: the ordinary unload path refuses while a subscriber
        // remains. If this ever stops being true the test below proves less
        // than it claims, so assert it rather than assume it.
        let refused = scheduler
            .unload_reactor("rx", TenantScope::tenant("acme"))
            .await;
        assert!(
            refused.is_err(),
            "unload_reactor should refuse while a subscriber remains; got {refused:?}"
        );
        assert_eq!(scheduler.reactors.read().await.len(), 1, "still loaded");

        let stopped = scheduler
            .halt_unowned_reactors(&[ReactorId::new(Some("acme"), "rx")])
            .await;

        assert_eq!(stopped.len(), 1, "the lost reactor must be stopped");
        assert!(
            scheduler.reactors.read().await.is_empty(),
            "halted reactor must be gone from the map"
        );

        scheduler.shutdown_all().await;
    }

    /// A usual unload can remove a reactor between the liveness check and the
    /// stop. That must do nothing: no panic, and no false "stopped".
    #[tokio::test]
    async fn halt_unowned_is_a_noop_for_a_reactor_that_is_not_loaded() {
        use crate::reactor::ownership::ReactorId;

        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        let stopped = scheduler
            .halt_unowned_reactors(&[ReactorId::new(Some("acme"), "never_loaded")])
            .await;
        assert!(stopped.is_empty(), "nothing was loaded, so nothing stopped");
    }

    /// The stop of the reactor of one tenant must not touch the reactor of the
    /// same name of another tenant. The owner key and the scheduler key must
    /// agree.
    #[tokio::test]
    async fn halt_unowned_is_tenant_scoped() {
        use crate::reactor::ownership::ReactorId;

        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());
        for tenant in ["acme", "globex"] {
            scheduler
                .load_graph(tenant_decl("pipeline", "rx", Some(tenant)))
                .await
                .unwrap_or_else(|e| panic!("tenant {tenant} should load: {e}"));
        }
        assert_eq!(scheduler.reactors.read().await.len(), 2);

        let stopped = scheduler
            .halt_unowned_reactors(&[ReactorId::new(Some("acme"), "rx")])
            .await;
        assert_eq!(stopped.len(), 1);

        let remaining = scheduler.list_reactors().await;
        assert_eq!(remaining.len(), 1, "globex's reactor must survive");
        assert_eq!(remaining[0].tenant_id.as_deref(), Some("globex"));

        scheduler.shutdown_all().await;
    }

    /// Two tenants load a graph AND a reactor with the SAME names on ONE shared
    /// scheduler. Both stay, and neither replaces the other.
    #[tokio::test]
    async fn two_tenants_same_graph_and_reactor_names_coexist() {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        for tenant in ["acme", "globex"] {
            scheduler
                .load_graph(tenant_decl("pipeline", "rx", Some(tenant)))
                .await
                .unwrap_or_else(|e| panic!("tenant {tenant} should load its own graph: {e}"));
        }

        assert_eq!(scheduler.reactors.read().await.len(), 2);
        assert_eq!(scheduler.graph_to_reactor.read().await.len(), 2);
        assert_eq!(scheduler.graph_topologies.read().await.len(), 2);

        let graphs = scheduler.list_graphs().await;
        assert_eq!(graphs.len(), 2);
        let mut tenants: Vec<Option<String>> = graphs.iter().map(|g| g.tenant_id.clone()).collect();
        tenants.sort();
        assert_eq!(
            tenants,
            vec![Some("acme".to_string()), Some("globex".to_string())]
        );
        assert!(graphs.iter().all(|g| g.name == "pipeline"));

        let reactors = scheduler.list_reactors().await;
        assert_eq!(reactors.len(), 2);
        assert!(reactors.iter().all(|r| r.name == "rx"));

        scheduler.shutdown_all().await;
    }

    /// The unload of the graph of one tenant leaves the graph and the reactor
    /// of the other tenant running.
    #[tokio::test]
    async fn unload_graph_is_tenant_scoped() {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        for tenant in ["acme", "globex"] {
            scheduler
                .load_graph(tenant_decl("pipeline", "rx", Some(tenant)))
                .await
                .unwrap();
        }

        scheduler
            .unload_graph("pipeline", TenantScope::tenant("acme"))
            .await
            .expect("acme unloads its own graph");

        // Only globex's entries remain — and they are globex's.
        let reactors = scheduler.list_reactors().await;
        assert_eq!(reactors.len(), 1);
        assert_eq!(reactors[0].tenant_id.as_deref(), Some("globex"));
        let graphs = scheduler.list_graphs().await;
        assert_eq!(graphs.len(), 1);
        assert_eq!(graphs[0].tenant_id.as_deref(), Some("globex"));
        assert_eq!(scheduler.graph_topologies.read().await.len(), 1);

        scheduler.shutdown_all().await;
    }

    /// A tenant cannot see, unbind or stop the reactor of another tenant.
    #[tokio::test]
    async fn other_tenants_reactors_are_unreachable() {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .unwrap();

        let outsider = TenantScope::tenant("globex");
        assert!(
            scheduler
                .reactor_accumulator_names("rx", outsider)
                .await
                .is_none()
        );
        assert!(scheduler.unload_reactor("rx", outsider).await.is_err());
        assert!(
            scheduler
                .unbind_graph_from_reactor("pipeline", outsider)
                .await
                .is_err()
        );
        assert!(
            scheduler
                .bind_graph_to_reactor(
                    "intruder".to_string(),
                    "rx".to_string(),
                    outsider,
                    nop_graph_fn(),
                )
                .await
                .is_err()
        );

        // The owner's entries are untouched.
        assert!(
            scheduler
                .reactor_accumulator_names("rx", TenantScope::tenant("acme"))
                .await
                .is_some()
        );
        assert_eq!(scheduler.reactors.read().await.len(), 1);

        scheduler.shutdown_all().await;
    }

    /// EMBEDDED USE: with `tenant_id: None` everywhere, the keys are bare
    /// names. The full life of a graph behaves as it did before the tenant
    /// keys. A tenant view still finds the reactor with no tenant, as a
    /// fallback.
    #[tokio::test]
    async fn untenanted_lifecycle_is_unchanged_and_globally_addressable() {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        scheduler
            .load_graph(tenant_decl("pipeline", "rx", None))
            .await
            .unwrap();

        let key = scheduler
            .reactors
            .read()
            .await
            .keys()
            .next()
            .unwrap()
            .clone();
        assert_eq!(key, TenantKey::new(None, "rx"));

        // Untenanted callers address it by bare name, as always…
        assert!(
            scheduler
                .reactor_accumulator_names("rx", TenantScope::untenanted())
                .await
                .is_some()
        );
        // …and a tenant-scoped caller reaches it through the untenanted
        // fallback, which is how an embedded/inventory reactor stays usable
        // once a deployment grows tenants.
        assert!(
            scheduler
                .reactor_accumulator_names("rx", TenantScope::tenant("acme"))
                .await
                .is_some()
        );

        scheduler
            .unload_graph("pipeline", TenantScope::untenanted())
            .await
            .unwrap();
        assert!(scheduler.reactors.read().await.is_empty());
        assert!(scheduler.graph_to_reactor.read().await.is_empty());
        assert!(scheduler.graph_topologies.read().await.is_empty());
    }

    /// A tenant can subscribe to an upstream reactor with no tenant (embedded
    /// use). `unload_graph` follows the bind back to that exact entry. It does
    /// not look for a reactor of the same name in the tenant of the
    /// subscriber.
    #[tokio::test]
    async fn tenant_graph_can_bind_untenanted_upstream() {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        scheduler
            .load_reactor(
                "upstream".to_string(),
                vec![AccumulatorDeclaration {
                    name: "alpha".to_string(),
                    factory: Arc::new(TestAccumulatorFactory),
                }],
                ReactionMode::WhenAny,
                InputStrategy::Latest,
                None,
                vec![],
                None,
            )
            .await
            .unwrap();

        scheduler
            .bind_graph_to_reactor(
                "subscriber".to_string(),
                "upstream".to_string(),
                TenantScope::tenant("acme"),
                nop_graph_fn(),
            )
            .await
            .expect("a tenant may subscribe to an untenanted upstream");

        // The binding records the UNTENANTED reactor key…
        let bound = scheduler
            .graph_to_reactor
            .read()
            .await
            .get(&TenantKey::new(Some("acme"), "subscriber"))
            .cloned();
        assert_eq!(bound, Some(TenantKey::new(None, "upstream")));

        // …and unloading the subscriber (its last subscriber) tears down that
        // exact reactor.
        scheduler
            .unload_graph("subscriber", TenantScope::tenant("acme"))
            .await
            .unwrap();
        assert!(scheduler.reactors.read().await.is_empty());
    }

    /// The same graph name from two packages in the same tenant is still
    /// "already loaded": a clear collision in one tenant.
    #[tokio::test]
    async fn same_tenant_duplicate_graph_is_rejected() {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        scheduler
            .load_graph(tenant_decl("pipeline", "rx_a", Some("acme")))
            .await
            .unwrap();
        let err = scheduler
            .load_graph(tenant_decl("pipeline", "rx_b", Some("acme")))
            .await
            .expect_err("a second package in the same tenant must not silently replace");
        assert!(err.contains("already loaded"), "{err}");

        scheduler.shutdown_all().await;
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1053: on a server every graph has a tenant; `public` is one
    // -----------------------------------------------------------------------

    /// A scheduler whose registry requires tenants refuses a graph or a
    /// reactor with no tenant. So the allow-all policy cannot exist on a
    /// server.
    #[tokio::test]
    async fn t1053_server_scheduler_refuses_a_graph_with_no_tenant() {
        let registry = EndpointRegistry::requiring_tenants();
        let scheduler = ComputationGraphScheduler::new(registry.clone());

        let err = scheduler
            .load_graph(tenant_decl("pipeline", "rx", None))
            .await
            .expect_err("an untenanted graph must be refused");
        assert!(err.contains("has no tenant"), "{err}");

        let err = scheduler
            .load_reactor(
                "rx".to_string(),
                vec![],
                ReactionMode::WhenAny,
                InputStrategy::Latest,
                None,
                vec![],
                None,
            )
            .await
            .expect_err("an untenanted reactor must be refused");
        assert!(err.contains("has no tenant"), "{err}");

        let err = scheduler
            .bind_graph_to_reactor(
                "pipeline".to_string(),
                "rx".to_string(),
                TenantScope::untenanted(),
                nop_graph_fn(),
            )
            .await
            .expect_err("an untenanted bind must be refused");
        assert!(err.contains("has no tenant"), "{err}");

        assert!(scheduler.list_graphs().await.is_empty());
        assert!(scheduler.list_reactors().await.is_empty());
        assert!(registry.list_accumulator_keys().await.is_empty());
        assert!(registry.list_reactor_keys().await.is_empty());
    }

    /// The test loads a graph of the `public` tenant as the reconciler of the
    /// admin runner does: with `tenant_id = Some("public")`. Its status has
    /// that tenant. The key of another tenant and a key with no tenant cannot
    /// reach its endpoints.
    #[tokio::test]
    async fn t1053_public_graph_is_closed_to_other_tenants_and_to_no_tenant_keys() {
        use crate::reactor::endpoints::{EndpointScope, KeyContext, ReactorOp};

        let registry = EndpointRegistry::requiring_tenants();
        let scheduler = ComputationGraphScheduler::new(registry.clone());
        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("public")))
            .await
            .expect("a public graph loads");

        let graphs = scheduler.list_graphs().await;
        assert_eq!(graphs.len(), 1);
        assert_eq!(graphs[0].tenant_id.as_deref(), Some("public"));
        let reactors = scheduler.list_reactors().await;
        assert_eq!(reactors.len(), 1);
        assert_eq!(reactors[0].tenant_id.as_deref(), Some("public"));

        let id = uuid::Uuid::new_v4();
        let key = |tenant, is_admin| KeyContext {
            key_id: &id,
            tenant_id: tenant,
            is_admin,
        };
        for outsider in [key(Some("acme"), false), key(None, false)] {
            assert!(
                registry
                    .check_accumulator_auth("pipeline_acc", &outsider)
                    .await
                    .is_err()
            );
            for op in [ReactorOp::ForceFire, ReactorOp::Pause, ReactorOp::Resume] {
                assert!(
                    registry
                        .check_reactor_op_auth("rx", &outsider, &op)
                        .await
                        .is_err()
                );
                // The graph name is an alias of its reactor: closed too.
                assert!(
                    registry
                        .check_reactor_op_auth("pipeline", &outsider, &op)
                        .await
                        .is_err()
                );
            }
            assert!(
                registry
                    .list_accumulators_with_health_for_key(&outsider)
                    .await
                    .is_empty()
            );
            assert!(
                registry
                    .send_to_accumulator(
                        "pipeline_acc",
                        EndpointScope::from_key_context(&outsider),
                        b"{}".to_vec()
                    )
                    .await
                    .is_err()
            );
        }

        let public = key(Some("public"), false);
        assert!(
            registry
                .check_accumulator_auth("pipeline_acc", &public)
                .await
                .is_ok()
        );
        assert!(
            registry
                .check_reactor_op_auth("rx", &public, &ReactorOp::ForceFire)
                .await
                .is_ok()
        );
        let admin = key(None, true);
        assert!(
            registry
                .check_accumulator_auth("pipeline_acc", &admin)
                .await
                .is_ok()
        );

        scheduler.shutdown_all().await;
    }

    /// The search across tenants for a foreign accumulator is for an admin.
    /// A caller with no tenant that is not an admin finds nothing.
    #[tokio::test]
    async fn t1053_foreign_lookup_across_tenants_needs_admin() {
        let registry = EndpointRegistry::requiring_tenants();
        let mut scheduler = ComputationGraphScheduler::new(registry.clone());
        scheduler.set_ownership(Arc::new(FakeOwnership {
            refuse_claim: std::sync::atomic::AtomicBool::new(true),
            ..Default::default()
        }));
        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
            .await
            .expect("load succeeds even when the claim is lost");

        assert!(
            scheduler
                .foreign_reactor_for_accumulator(TenantScope::untenanted(), "pipeline_acc")
                .await
                .is_none(),
            "no tenant and not admin must not resolve another tenant's accumulator"
        );
        let hit = scheduler
            .foreign_reactor_for_accumulator(TenantScope::admin(), "pipeline_acc")
            .await
            .expect("an admin resolves the unique match");
        assert_eq!(hit.tenant_id.as_deref(), Some("acme"));
        assert!(
            scheduler
                .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "pipeline_acc")
                .await
                .is_some()
        );
    }
}
