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

//! Turns the package metadata that the host loads over FFI into the types of
//! `ComputationGraphScheduler`.
//!
//! It converts `GraphPackageMetadata` and the library data into a
//! `ComputationGraphDeclaration`. The declaration has `AccumulatorFactory`
//! implementations, and a `CompiledGraphFn` that calls `execute_graph()` over
//! fidius FFI.

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use cloacina_workflow_plugin::{GraphExecutionRequest, GraphPackageMetadata};

use crate::accumulator::{
    AccumulatorContext, AccumulatorRuntimeConfig, BatchAccumulator, BatchAccumulatorConfig,
    BoundarySender, StateAccumulator, accumulator_runtime, batch_accumulator_runtime, flush_signal,
    state_accumulator_runtime,
};
use crate::computation_graph::scheduler::{
    AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
    ComputationGraphDeclaration, ReactorDeclaration,
};
use crate::computation_graph::types::{GraphError, GraphResult, InputCache, SourceName};
use crate::reactor::runtime::{CompiledGraphFn, InputStrategy, ReactionMode};

/// A handle to a loaded FFI graph plugin, which stays loaded.
///
/// The host loads it once from the library bytes, and keeps it for the life of
/// the graph. Fidius calls are synchronous, and two of them must not run at the
/// same time. So a `Mutex` guards each `execute_graph` call.
pub struct LoadedGraphPlugin {
    handle: Arc<fidius_host::PluginHandle>,
    /// One `execute_graph` at a time.
    graph_call: std::sync::Mutex<()>,
    /// The accumulators that the library declares as `polling`, read once.
    polling: std::sync::OnceLock<Vec<String>>,
    // Keep the temp dir alive so the dylib file isn't deleted while loaded
    _temp_dir: tempfile::TempDir,
}

// Safety: fidius PluginHandle wraps a libloading::Library which is Send.
// We serialize access via Mutex so concurrent calls are safe.
unsafe impl Send for LoadedGraphPlugin {}
unsafe impl Sync for LoadedGraphPlugin {}

impl LoadedGraphPlugin {
    /// Loads a graph plugin from library bytes. It writes the library to a temp
    /// file, loads it with fidius, and keeps it loaded for the next calls.
    ///
    /// # Errors
    /// Returns an error text when the code cannot make or write the temp file, or the library
    /// does not load.
    /// Returns an error text when the library has no plugin, or its plugin interface version
    /// does not match.
    pub fn load(library_data: &[u8]) -> Result<Self, String> {
        let temp_dir =
            tempfile::TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e))?;

        let library_extension = if cfg!(target_os = "macos") {
            "dylib"
        } else if cfg!(target_os = "windows") {
            "dll"
        } else {
            "so"
        };

        let temp_path = temp_dir
            .path()
            .join(format!("graph_plugin.{}", library_extension));
        std::fs::write(&temp_path, library_data)
            .map_err(|e| format!("Failed to write library: {}", e))?;

        let loaded = crate::registry::loader::load_native_library(&temp_path)
            .map_err(|e| format!("Failed to load library: {}", e))?;
        // CLOACINA-T-1099: the graph's log lines go to this process's log.
        crate::registry::loader::package_loader::bind_engine_log(&loaded, &temp_path);

        let plugin = loaded
            .plugins
            .into_iter()
            .next()
            .ok_or_else(|| "No plugins in library".to_string())?;
        // CLOACINA-T-1209: no graph call into a library of another interface.
        crate::registry::plugin_interface::check_plugin_interface(plugin.info.interface_version)?;

        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        Ok(Self {
            handle: Arc::new(handle),
            graph_call: std::sync::Mutex::new(()),
            polling: std::sync::OnceLock::new(),
            _temp_dir: temp_dir,
        })
    }

    /// The poll function of the polling accumulator `accumulator` of the
    /// package, as a closure for `PollingAccumulatorFactory`
    /// (CLOACINA-T-1378). Each call runs one poll in the package through
    /// `invoke_accumulator_poll`, with `limit` as its time limit. It gives the
    /// value as JSON bytes. A poll that fails gives `None` and a log line. The
    /// closure blocks, so the runtime calls it on a blocking thread. A poll
    /// does not wait for a graph call of the same library.
    ///
    /// CLOACINA-T-1397: an error when the library has no poll function for
    /// `accumulator`. Then it has no method `invoke_accumulator_poll`, or it
    /// does not declare the accumulator with `#[polling_accumulator]`. No poll
    /// runs to find that out.
    ///
    /// # Errors
    /// Returns an error text when the library has no method `invoke_accumulator_poll`.
    /// Returns an error text when the library does not declare `accumulator` as a polling
    /// accumulator.
    pub fn poll_closure(
        self: &Arc<Self>,
        accumulator: &str,
        limit: std::time::Duration,
    ) -> Result<PollClosure, String> {
        let method =
            cloacina_workflow_plugin::__fidius_CloacinaPlugin::CloacinaPlugin_CAP_INVOKE_ACCUMULATOR_POLL
                .trailing_zeros();
        if let Some(missing) = missing_poll_function(
            accumulator,
            self.handle.has_capability(method),
            self.polling_accumulators(),
        ) {
            return Err(missing);
        }
        let plugin = self.clone();
        let accumulator = accumulator.to_string();
        let timeout_ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
        Ok(Arc::new(move || {
            let request = cloacina_workflow_plugin::AccumulatorPollRequest {
                accumulator_name: accumulator.clone(),
                timeout_ms,
            };
            let result: Result<cloacina_workflow_plugin::AccumulatorPollResult, _> = plugin
                .handle
                .call_method(METHOD_INVOKE_ACCUMULATOR_POLL, &(request,));
            match result {
                Ok(polled) => {
                    if let Some(error) = polled.error {
                        tracing::warn!(accumulator = %accumulator, "the poll gave no value: {error}");
                        return None;
                    }
                    polled.value_json.map(String::into_bytes)
                }
                Err(e) => {
                    tracing::warn!(accumulator = %accumulator, "the poll call failed: {e}");
                    None
                }
            }
        }))
    }

    /// The accumulators that the library declares with
    /// `#[polling_accumulator]`: those of the type `polling` in its own reactor
    /// and graph metadata.
    fn polling_accumulators(&self) -> &[String] {
        self.polling.get_or_init(|| {
            let reactors = call_get_reactor_metadata(&self.handle).unwrap_or_default();
            let graph = self
                .handle
                .call_method::<(), GraphPackageMetadata>(METHOD_GET_GRAPH_METADATA, &())
                .ok();
            reactors
                .iter()
                .flat_map(|r| r.accumulators.iter())
                .chain(graph.iter().flat_map(|g| g.accumulators.iter()))
                .filter(|acc| acc.accumulator_type == "polling")
                .map(|acc| acc.name.clone())
                .collect()
        })
    }

    /// Calls `execute_graph` on the loaded plugin.
    pub(crate) fn execute_graph(
        &self,
        request: GraphExecutionRequest,
    ) -> Result<cloacina_workflow_plugin::GraphExecutionResult, String> {
        let _one_at_a_time = self
            .graph_call
            .lock()
            .map_err(|e| format!("Plugin mutex poisoned: {}", e))?;
        self.handle
            .call_method(METHOD_EXECUTE_GRAPH, &(request,))
            .map_err(|e| format!("execute_graph FFI call failed: {}", e))
    }
}

/// Why a package library has no poll function for `accumulator`
/// (CLOACINA-T-1397), or `None` when it has one. `has_poll_method` tells if
/// the library has the method `invoke_accumulator_poll`. `declared_polling`
/// is the list of accumulators that the library declares with
/// `#[polling_accumulator]`.
fn missing_poll_function(
    accumulator: &str,
    has_poll_method: bool,
    declared_polling: &[String],
) -> Option<String> {
    if !has_poll_method {
        return Some(format!(
            "polling accumulator '{accumulator}' has no poll function: the package library has \
             no method `invoke_accumulator_poll`; build the package again with this version of \
             cloacina"
        ));
    }
    if !declared_polling.iter().any(|name| name == accumulator) {
        return Some(format!(
            "polling accumulator '{accumulator}' has no poll function: the package does not \
             declare '{accumulator}' with `#[polling_accumulator]`"
        ));
    }
    None
}

/// The method index constants of the version-2 `CloacinaPlugin` trait. Their
/// definitions are beside the trait in `cloacina-workflow-plugin`. This module
/// exports them again, so the users of
/// `crate::computation_graph::packaging_bridge::METHOD_*` keep their import
/// paths.
pub(crate) use cloacina_workflow_plugin::{
    METHOD_EXECUTE_GRAPH, METHOD_GET_CONSTRUCTOR_METADATA, METHOD_GET_GRAPH_METADATA,
    METHOD_GET_REACTOR_METADATA, METHOD_GET_TRIGGER_METADATA, METHOD_INVOKE_ACCUMULATOR_POLL,
};

/// Calls `get_reactor_metadata` (method index 4) on a loaded fidius plugin.
///
/// This is the host side that reads the reactor metadata of the
/// `cloacina::package!()` shell. Some plugins give
/// `CallError::NotImplemented { bit }` or `Ok(vec![])`: plugins built before
/// trait v2, or `_ffi` blocks of each macro with empty stubs. Both mean that
/// "the package declares no reactors". The reconciler then skips the reactor
/// step for that package.
///
/// # Errors
/// Returns an error text when the FFI call fails with an error other than `NotImplemented`.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn call_get_reactor_metadata(
    handle: &fidius_host::PluginHandle,
) -> Result<Vec<cloacina_workflow_plugin::ReactorPackageMetadata>, String> {
    match handle.call_method::<(), Vec<cloacina_workflow_plugin::ReactorPackageMetadata>>(
        METHOD_GET_REACTOR_METADATA,
        &(),
    ) {
        Ok(metadata) => Ok(metadata),
        Err(fidius_host::CallError::NotImplemented { .. }) => Ok(Vec::new()),
        Err(e) => Err(format!("get_reactor_metadata FFI call failed: {}", e)),
    }
}

/// Calls `get_constructor_metadata` (method index 10) on a loaded fidius
/// plugin. Gives the `constructor!(...)` nodes that the packaged workflow
/// declares, which the host resolves and injects. A plugin built before trait
/// v4 gives `CallError::NotImplemented`. This function then gives
/// `Ok(vec![])` ("the package declares no constructor nodes"). So older
/// packages still load with no change.
pub(crate) fn call_get_constructor_metadata(
    handle: &fidius_host::PluginHandle,
) -> Result<Vec<cloacina_workflow_plugin::ConstructorPackageMetadata>, String> {
    match handle.call_method::<(), Vec<cloacina_workflow_plugin::ConstructorPackageMetadata>>(
        METHOD_GET_CONSTRUCTOR_METADATA,
        &(),
    ) {
        Ok(metadata) => Ok(metadata),
        Err(fidius_host::CallError::NotImplemented { .. }) => Ok(Vec::new()),
        Err(e) => Err(format!("get_constructor_metadata FFI call failed: {}", e)),
    }
}

/// Calls `get_trigger_metadata` (method index 5) on a loaded fidius plugin.
///
/// The `NotImplemented` fallback is the same as for
/// `call_get_reactor_metadata`. The reconciler sends the cron entries (with a
/// `cron_expression`) to the cron scheduler, and the others to the runtime
/// trigger registry.
///
/// # Errors
/// Returns an error text when the FFI call fails with an error other than `NotImplemented`.
pub fn call_get_trigger_metadata(
    handle: &fidius_host::PluginHandle,
) -> Result<Vec<cloacina_workflow_plugin::TriggerPackageMetadata>, String> {
    match handle.call_method::<(), Vec<cloacina_workflow_plugin::TriggerPackageMetadata>>(
        METHOD_GET_TRIGGER_METADATA,
        &(),
    ) {
        Ok(metadata) => Ok(metadata),
        Err(fidius_host::CallError::NotImplemented { .. }) => Ok(Vec::new()),
        Err(e) => Err(format!("get_trigger_metadata FFI call failed: {}", e)),
    }
}

/// Converts FFI graph metadata and library data into a
/// `ComputationGraphDeclaration` that the `ComputationGraphScheduler` can
/// load.
///
/// This function loads the library once. The `CompiledGraphFn` closure keeps
/// the handle, and each reactor fire uses it again.
///
/// An error when a polling accumulator of the graph has no poll function
/// (CLOACINA-T-1397).
///
/// # Errors
/// Returns an error text when an accumulator of the graph cannot get a factory.
/// An example is a polling accumulator with no poll function.
pub fn build_declaration_from_ffi(
    graph_meta: &GraphPackageMetadata,
    library_data: Vec<u8>,
) -> Result<ComputationGraphDeclaration, String> {
    build_declaration_from_ffi_in(graph_meta, library_data, None)
}

/// [`build_declaration_from_ffi`] with an EXPLICIT provider tree.
/// `provider_root` is where the reconciler put the providers that this
/// package carries. Each accumulator of the declaration that uses a provider
/// resolves there. It does not use the ambient state, which the load of
/// another tenant at the same time can change.
pub(crate) fn build_declaration_from_ffi_in(
    graph_meta: &GraphPackageMetadata,
    library_data: Vec<u8>,
    provider_root: Option<&std::path::Path>,
) -> Result<ComputationGraphDeclaration, String> {
    // Load the library once and keep the handle for reuse.
    // If loading fails (e.g., in tests with fake data), the graph function
    // returns an error on every call instead of panicking at construction.
    match LoadedGraphPlugin::load(&library_data) {
        Ok(plugin) => declaration_from_plugin(graph_meta, Arc::new(plugin), provider_root),
        Err(e) => {
            let error_msg = format!("Graph plugin library failed to load: {}", e);
            tracing::warn!("{}", error_msg);
            let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
                let msg = error_msg.clone();
                Box::pin(async move { GraphResult::error(GraphError::Execution(msg)) })
            });
            declaration_with_graph_fn(graph_meta, graph_fn, provider_root)
        }
    }
}

/// The declaration of a graph whose function runs in `plugin`, a package
/// library that the host loaded already. Its polling accumulators poll in the same
/// library (CLOACINA-T-1378). An error when the library has no poll function
/// for one of them (CLOACINA-T-1397).
///
/// # Errors
/// Returns an error text when an accumulator of the graph cannot get a factory.
/// An example is a polling accumulator with no poll function.
pub fn declaration_from_plugin(
    graph_meta: &GraphPackageMetadata,
    plugin: Arc<LoadedGraphPlugin>,
    provider_root: Option<&std::path::Path>,
) -> Result<ComputationGraphDeclaration, String> {
    let library = plugin.clone();
    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let plugin = plugin.clone();
        Box::pin(async move { execute_graph_via_ffi(&plugin, &cache).await })
    });
    declaration_with(graph_meta, graph_fn, provider_root, Some(&library))
}

/// [`build_declaration_from_ffi_in`] that fails when the graph library does
/// not open (CLOACINA-T-1153). The package load fails with the reason. So no
/// graph loads that fails at each firing.
pub(crate) fn try_build_declaration_from_ffi_in(
    graph_meta: &GraphPackageMetadata,
    library_data: &[u8],
    provider_root: Option<&std::path::Path>,
) -> Result<ComputationGraphDeclaration, String> {
    let plugin = Arc::new(LoadedGraphPlugin::load(library_data).map_err(|e| {
        format!(
            "the library of computation graph '{}' cannot be opened: {}",
            graph_meta.graph_name, e
        )
    })?);
    declaration_from_plugin(graph_meta, plugin, provider_root)
}

/// The input strategy a package names: `"sequential"`, else `latest`.
pub fn input_strategy_named(name: &str) -> InputStrategy {
    match name {
        "sequential" => InputStrategy::Sequential,
        _ => InputStrategy::Latest,
    }
}

/// Gives a graph declaration the `input_strategy` of the manifest, when the
/// manifest names one (CLOACINA-T-1135). A Python graph declaration starts
/// with `latest`. The load in process and the describe child of the compiler
/// both call this. So the graph runs with the strategy of the stored
/// document.
pub fn apply_manifest_input_strategy(
    declaration: &mut ComputationGraphDeclaration,
    manifest_strategy: Option<&str>,
) {
    if let Some(name) = manifest_strategy {
        declaration.reactor.strategy = input_strategy_named(name);
    }
}

/// The declaration of a graph from its metadata, with `graph_fn` as the
/// function a firing runs. An error when a polling accumulator of the graph
/// has no poll function (CLOACINA-T-1397).
///
/// # Errors
/// Returns an error text when an accumulator of the graph cannot get a factory.
/// An example is a polling accumulator with no poll function.
pub fn declaration_with_graph_fn(
    graph_meta: &GraphPackageMetadata,
    graph_fn: CompiledGraphFn,
    provider_root: Option<&std::path::Path>,
) -> Result<ComputationGraphDeclaration, String> {
    declaration_with(graph_meta, graph_fn, provider_root, None)
}

/// [`declaration_with_graph_fn`], with the package library that the graph's
/// polling accumulators poll in (CLOACINA-T-1378).
fn declaration_with(
    graph_meta: &GraphPackageMetadata,
    graph_fn: CompiledGraphFn,
    provider_root: Option<&std::path::Path>,
    library: Option<&Arc<LoadedGraphPlugin>>,
) -> Result<ComputationGraphDeclaration, String> {
    let criteria = match graph_meta.reaction_mode.as_str() {
        "when_all" => ReactionMode::WhenAll,
        _ => ReactionMode::WhenAny,
    };

    let strategy = input_strategy_named(&graph_meta.input_strategy);

    // Create accumulator factories from FFI metadata
    let accumulators = graph_meta
        .accumulators
        .iter()
        .map(|acc_entry| {
            let factory = accumulator_factory_for(
                AccumulatorOwner::default(),
                &acc_entry.name,
                &acc_entry.accumulator_type,
                &acc_entry.config,
                provider_root,
                library,
            )
            .map_err(|e| {
                format!(
                    "computation graph '{}' of package '{}': {e}",
                    graph_meta.graph_name, graph_meta.package_name
                )
            })?;
            Ok(AccumulatorDeclaration {
                name: acc_entry.name.clone(),
                factory,
            })
        })
        .collect::<Result<_, String>>()?;

    Ok(ComputationGraphDeclaration {
        name: graph_meta.graph_name.clone(),
        accumulators,
        reactor: ReactorDeclaration {
            criteria,
            strategy,
            graph_fn,
            // CLOACINA-T-0830: the FFI/cdylib packaged path doesn't yet carry a
            // reactor-constructor reference through `GraphPackageMetadata`
            // (deferred — see `dispatch_package_reactors_into_scheduler_in`). Native
            // dirty-flag firing only for this path.
            constructor: None,
        },
        tenant_id: None, // Set by the reconciler based on package ownership
        // Propagate the explicit reactor name from the FFI metadata
        // (CLOACINA-T-0544 M5). `Some(name)` opts the graph into shared-reactor
        // binding — packages built from `#[computation_graph(trigger =
        // reactor(R))]` now plumb R's name all the way to the scheduler,
        // so two packages naming the same reactor share one runtime
        // instance via M2's idempotent path. `None` (today's bundled-form
        // default and pre-M5 packages via `#[serde(default)]`) keeps the
        // synthesized per-graph reactor name and 1:1 lifecycle.
        reactor_name: graph_meta.trigger_reactor.clone(),
        topology: graph_meta.graph_data_json.clone(),
    })
}

/// Converts an [`InputCache`] snapshot into the cache shape of the FFI wire:
/// source name → UTF-8 JSON string. The FFI graph call uses it. Boundary
/// frames are `bincode(Vec<u8>)` of raw event JSON. A value that is not UTF-8
/// becomes hex text.
pub(crate) fn input_cache_to_ffi_cache(
    cache: &InputCache,
) -> Result<HashMap<String, String>, String> {
    let cache_snapshot = cache.snapshot();
    let mut ffi_cache: HashMap<String, String> = HashMap::new();
    for source_name in cache_snapshot.sources() {
        if let Some(raw_bytes) = cache_snapshot.get_raw(source_name.as_str()) {
            match bincode::deserialize::<Vec<u8>>(raw_bytes) {
                Ok(original_bytes) => {
                    let json_str = String::from_utf8(original_bytes).unwrap_or_else(|e| {
                        tracing::warn!(
                            source = source_name.as_str(),
                            "cache entry is not valid UTF-8, hex-encoding: {}",
                            e
                        );
                        raw_bytes.iter().map(|b| format!("{:02x}", b)).collect()
                    });
                    ffi_cache.insert(source_name.as_str().to_string(), json_str);
                }
                Err(e) => {
                    return Err(format!(
                        "Failed to deserialize cache entry '{}' for FFI: {}",
                        source_name.as_str(),
                        e
                    ));
                }
            }
        }
    }
    Ok(ffi_cache)
}

/// Runs a computation graph over FFI, with the plugin handle that the host
/// loaded already.
async fn execute_graph_via_ffi(plugin: &Arc<LoadedGraphPlugin>, cache: &InputCache) -> GraphResult {
    let ffi_cache = match input_cache_to_ffi_cache(cache) {
        Ok(c) => c,
        Err(e) => return GraphResult::error(GraphError::Serialization(e)),
    };

    let request = GraphExecutionRequest { cache: ffi_cache };

    // FFI call is synchronous — run in a blocking task
    let plugin = plugin.clone();
    let result = tokio::task::spawn_blocking(move || plugin.execute_graph(request)).await;

    match result {
        Ok(Ok(ffi_result)) => {
            if ffi_result.success {
                // CLOACINA-T-0775: keep the terminal outputs as JSON (for the
                // per-fire output history) in addition to the type-erased boxes.
                let outputs_json: Vec<serde_json::Value> = ffi_result
                    .terminal_outputs_json
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|json_str| {
                        serde_json::from_str::<serde_json::Value>(&json_str).ok()
                    })
                    .collect();
                let outputs: Vec<Box<dyn std::any::Any + Send>> = outputs_json
                    .iter()
                    .cloned()
                    .map(|v| Box::new(v) as Box<dyn std::any::Any + Send>)
                    .collect();
                GraphResult::completed_with_json(outputs, outputs_json)
            } else {
                let error_msg = ffi_result
                    .error
                    .unwrap_or_else(|| "unknown FFI execution error".to_string());
                GraphResult::error(GraphError::NodeExecution(error_msg))
            }
        }
        Ok(Err(e)) => GraphResult::error(GraphError::NodeExecution(format!(
            "FFI execute_graph call failed: {}",
            e
        ))),
        Err(join_err) => GraphResult::error(GraphError::NodeExecution(format!(
            "FFI execute_graph panicked: {}",
            join_err
        ))),
    }
}

/// The factory of a `passthrough` accumulator of a package that the host loads
/// over FFI.
///
/// The accumulator gets serialized events on its socket (for example, from a
/// WebSocket), and sends them on to the reactor. The processing is in the
/// `execute_graph()` of the FFI plugin.
pub struct PassthroughAccumulatorFactory;

struct GenericPassthroughAccumulator;

#[async_trait::async_trait]
impl crate::accumulator::Accumulator for GenericPassthroughAccumulator {
    type Output = Vec<u8>;

    fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
        Some(event)
    }
}

impl AccumulatorFactory for PassthroughAccumulatorFactory {
    fn boundary_is_json(&self) -> bool {
        true
    }

    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(64);

        let checkpoint = config.dal.map(|dal| {
            crate::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
        });

        let sender = BoundarySender::with_freshness(
            boundary_tx,
            SourceName::new(&name),
            config.freshness.clone(),
        )
        .with_value_limit(config.value_max_bytes);
        let ctx = AccumulatorContext {
            output: sender,
            name: name.clone(),
            shutdown: shutdown_rx,
            checkpoint,
            health: config.health_tx,
        };

        let handle = tokio::spawn(accumulator_runtime(
            GenericPassthroughAccumulator,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));

        (socket_tx, handle)
    }
}

/// The factory of a `stream` accumulator with a PROVIDER. The source of the
/// accumulator comes from a constructor provider that the package carries
/// (for example, `cloacina-provider-kafka`). It does not come from backend
/// code in the host.
///
/// `accumulator_factory_for` uses it for each `stream` accumulator. The config
/// of the accumulator carries a `provider` key:
///
/// ```toml
/// [[metadata.accumulators]]
/// name = "ticks"
/// accumulator_type = "stream"
/// [metadata.accumulators.config]
/// provider = "cloacina-provider-kafka"   # routing: which bundled provider
/// constructor = "kafka_source"           # routing: which member (default = provider's convention)
/// broker = "{{ KAFKA_BROKER }}"          # member #[config] (name-keyed, templated)
/// topic = "tour.ticks"
/// group = "cg-feature-tour-group"
/// ```
///
/// The provider resolves from the provider search path of the process: the
/// `providers/` tree where the reconciler unpacks bundled providers. Fidius
/// `call_streaming` drives the `source` of its member, and
/// `ProviderStreamSource` drains it onto the boundary channel. A load failure
/// is LOUD: an ERROR log and the health `Disconnected`. It never becomes a
/// passthrough with no sign.
pub struct ProviderStreamAccumulatorFactory {
    /// The full accumulator config. `provider` and `constructor` choose the
    /// provider and the member. The other keys are the `#[config]` values of
    /// the member, which can be `{{ VAR }}` templates.
    config: std::collections::HashMap<String, String>,
    /// The provider tree in which this accumulator resolves. The factory
    /// CAPTURES it when the code builds the declaration. The source loads in a
    /// spawned task, which can run long after the load. In a shared server
    /// process, the load of another tenant can change an ambient path before
    /// then. With the directory fixed at the declaration, the accumulator
    /// resolves in the tree of its own package.
    provider_root: Option<std::path::PathBuf>,
}

impl ProviderStreamAccumulatorFactory {
    /// CAPTURES the provider search path that applies NOW as the root of this
    /// accumulator. That is the ambient scope of a package import, else the
    /// path of the process, the environment or the default.
    pub fn new(config: std::collections::HashMap<String, String>) -> Self {
        #[cfg(feature = "constructors-wasm")]
        let provider_root = Some(crate::registry::loader::provider_search_path());
        #[cfg(not(feature = "constructors-wasm"))]
        let provider_root = None;
        Self {
            config,
            provider_root,
        }
    }

    /// Uses an EXPLICIT provider tree: the tree that the reconciler made for
    /// the package that declares this accumulator.
    pub(crate) fn new_in(
        config: std::collections::HashMap<String, String>,
        provider_root: std::path::PathBuf,
    ) -> Self {
        Self {
            config,
            provider_root: Some(provider_root),
        }
    }
}

impl AccumulatorFactory for ProviderStreamAccumulatorFactory {
    fn boundary_is_json(&self) -> bool {
        true
    }

    /// The declared `commit` of the config of the member, with its `{{ VAR }}`
    /// resolved (CLOACINA-T-1381). A value that does not resolve gives `None`
    /// here. The start of the source then fails with the variable.
    fn commit_mode(&self) -> Option<String> {
        let declared = self.config.get("commit")?;
        crate::var::resolve_template(declared)
            .ok()
            .map(|mode| mode.trim().to_string())
    }

    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(1024);

        let checkpoint = config.dal.map(|dal| {
            crate::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
        });
        let sender = BoundarySender::with_freshness(
            boundary_tx,
            SourceName::new(&name),
            config.freshness.clone(),
        )
        .with_value_limit(config.value_max_bytes);
        let health_tx = config.health_tx.clone();
        let ctx = AccumulatorContext {
            output: sender,
            name: name.clone(),
            shutdown: shutdown_rx,
            checkpoint,
            health: config.health_tx,
        };

        let provider = self.config.get("provider").cloned().unwrap_or_default();
        let constructor = self
            .config
            .get("constructor")
            .cloned()
            .unwrap_or_else(|| "kafka_source".to_string());
        let member_config: std::collections::HashMap<String, String> = self
            .config
            .iter()
            .filter(|(k, _)| !["provider", "constructor", "backend"].contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        // CLOACINA-T-0925: the root bound at declaration time, moved into the
        // spawned task so the resolution below reads no shared state.
        #[cfg_attr(not(feature = "constructors-wasm"), allow(unused_variables))]
        let provider_root = self.provider_root.clone();

        #[cfg(feature = "constructors-wasm")]
        let handle = tokio::spawn(async move {
            // CLOACINA-T-0898: the host-compiled kafka backend is gone — a stream
            // accumulator MUST name its provider. Fail loudly, not passthrough.
            if provider.is_empty() {
                tracing::error!(
                    accumulator = %name,
                    "stream accumulator declares no `provider` — host-compiled stream \
                     backends were removed (CLOACI-T-0898); set `provider`/`constructor` \
                     in [metadata.accumulators.config] and bundle the provider via \
                     [metadata.providers] (e.g. cloacina-provider-kafka)"
                );
                if let Some(tx) = &health_tx {
                    let _ = tx.send(crate::accumulator::AccumulatorHealth::Disconnected);
                }
                return;
            }
            // Resolve `{{ VAR }}` templates in every member config value (the
            // treatment the old host kafka source gave `broker`); a missing var
            // is a loud load failure, not a silent misconfiguration.
            let mut resolved = std::collections::HashMap::new();
            for (k, v) in member_config {
                match crate::var::resolve_template(&v) {
                    Ok(rv) => {
                        resolved.insert(k, rv);
                    }
                    Err(missing) => {
                        let names = missing
                            .iter()
                            .map(|e| e.to_string())
                            .collect::<Vec<_>>()
                            .join("; ");
                        tracing::error!(
                            accumulator = %name,
                            provider = %provider,
                            "provider stream accumulator FAILED: cannot resolve config var \
                             '{k}': {names}"
                        );
                        if let Some(tx) = &health_tx {
                            let _ = tx.send(crate::accumulator::AccumulatorHealth::Disconnected);
                        }
                        return;
                    }
                }
            }

            let search_path =
                provider_root.unwrap_or_else(crate::registry::loader::provider_search_path);
            match crate::registry::loader::constructor_loader::load_stream_accumulator_source_from_config_in(
                &search_path,
                &provider,
                &constructor,
                &resolved,
            )
            .await
            {
                Ok(source) => {
                    tracing::info!(
                        accumulator = %name,
                        provider = %provider,
                        constructor = %constructor,
                        "provider-backed stream accumulator started (native, trusted)"
                    );
                    crate::accumulator::accumulator_runtime_with_source(
                        GenericPassthroughAccumulator,
                        ctx,
                        socket_rx,
                        AccumulatorRuntimeConfig::default(),
                        source,
                    )
                    .await;
                }
                Err(e) => {
                    // LOUD failure (CLOACINA-T-0898 item 3): the reactor will see this
                    // accumulator as Disconnected instead of silently running a
                    // passthrough that never fires.
                    tracing::error!(
                        accumulator = %name,
                        provider = %provider,
                        constructor = %constructor,
                        "provider stream accumulator FAILED to load: {e}"
                    );
                    if let Some(tx) = &health_tx {
                        let _ = tx.send(crate::accumulator::AccumulatorHealth::Disconnected);
                    }
                }
            }
        });

        #[cfg(not(feature = "constructors-wasm"))]
        let handle = {
            let _ = (provider, constructor, member_config, health_tx);
            tracing::error!(
                accumulator = %name,
                "provider-backed stream accumulator requires the 'constructors-wasm' feature; \
                 boundaries will NOT flow"
            );
            tokio::spawn(accumulator_runtime(
                GenericPassthroughAccumulator,
                ctx,
                socket_rx,
                AccumulatorRuntimeConfig::default(),
            ))
        };

        (socket_tx, handle)
    }
}

/// The factory of a `state` accumulator, for packages loaded over FFI and for
/// Python packages.
///
/// It starts `state_accumulator_runtime::<serde_json::Value>` with a
/// `VecDeque` of the given capacity. This is the host side of
/// `@cloaca.state_accumulator(capacity=N)` and of the Rust
/// `#[state_accumulator(capacity=…)]`. The buffer keeps the values pushed over
/// the socket, and the runtime stores it on each write. The runtime sends the
/// full list back as the boundary. So the graph can use its own state on the
/// next fire.
///
/// The capacity modes (see `StateAccumulator`):
/// - `> 0`: a limit. At the capacity, it removes the oldest value.
/// - `< 0`: no limit. The buffer grows.
/// - `0`: a sink that only takes writes. It sends no history back.
pub struct StateAccumulatorFactory {
    capacity: i32,
}

impl StateAccumulatorFactory {
    /// Makes a factory for state accumulators with this capacity.
    pub fn new(capacity: i32) -> Self {
        Self { capacity }
    }
}

impl AccumulatorFactory for StateAccumulatorFactory {
    fn boundary_is_json(&self) -> bool {
        true
    }

    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(1024);

        let checkpoint = config.dal.map(|dal| {
            crate::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
        });

        let sender = BoundarySender::with_freshness(
            boundary_tx,
            SourceName::new(&name),
            config.freshness.clone(),
        )
        .with_value_limit(config.value_max_bytes);
        let ctx = AccumulatorContext {
            output: sender,
            name: name.clone(),
            shutdown: shutdown_rx,
            checkpoint,
            health: config.health_tx,
        };

        let acc = StateAccumulator::<serde_json::Value>::new(self.capacity);
        let handle = tokio::spawn(state_accumulator_runtime(acc, ctx, socket_rx));

        (socket_tx, handle)
    }
}

/// Reads the capacity of a state accumulator from its config map. The default
/// is `0` (a sink that only takes writes) when the key is absent or does not
/// parse.
fn state_capacity_from_config(config: &std::collections::HashMap<String, String>) -> i32 {
    config
        .get("capacity")
        .and_then(|c| c.parse::<i32>().ok())
        .unwrap_or(0)
}

/// A generic batch accumulator for the packaged path, which collects a list.
/// Socket events come in as JSON bytes, the same wire as for the passthrough
/// and state accumulators. On a flush, it sends the whole batch as a JSON
/// array. So the boundary has the shape that the FFI cache expects:
/// `bincode(Vec<u8>)` of JSON (see `input_cache_to_ffi_cache`). This is what
/// `state_window_frame` does for the state accumulator.
struct JsonListBatchAccumulator;

impl BatchAccumulator for JsonListBatchAccumulator {
    type Output = Vec<u8>;

    fn process_batch(&mut self, events: Vec<Vec<u8>>) -> Option<Vec<u8>> {
        let list: Vec<serde_json::Value> = events
            .iter()
            .filter_map(|e| serde_json::from_slice(e).ok())
            .collect();
        if list.is_empty() {
            return None;
        }
        serde_json::to_vec(&list).ok()
    }
}

/// The factory of a packaged batch accumulator. The accumulator keeps socket
/// events in a buffer. It flushes the whole buffer as one boundary on the
/// flush interval, or when the buffer is full. Like `StateAccumulatorFactory`,
/// the socket feeds it. So it fits the spawn contract with no FFI change.
pub(crate) struct BatchAccumulatorFactory {
    flush_interval: Option<std::time::Duration>,
    max_buffer_size: Option<usize>,
}

impl BatchAccumulatorFactory {
    pub(crate) fn new(
        flush_interval: Option<std::time::Duration>,
        max_buffer_size: Option<usize>,
    ) -> Self {
        Self {
            flush_interval,
            max_buffer_size,
        }
    }
}

impl AccumulatorFactory for BatchAccumulatorFactory {
    fn boundary_is_json(&self) -> bool {
        true
    }

    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(1024);
        let (flush_tx, flush_rx) = flush_signal();

        let checkpoint = config.dal.map(|dal| {
            crate::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
        });
        let sender = BoundarySender::with_freshness(
            boundary_tx,
            SourceName::new(&name),
            config.freshness.clone(),
        )
        .with_value_limit(config.value_max_bytes);
        let ctx = AccumulatorContext {
            output: sender,
            name: name.clone(),
            shutdown: shutdown_rx,
            checkpoint,
            health: config.health_tx,
        };
        let batch_cfg = BatchAccumulatorConfig {
            flush_interval: self.flush_interval,
            max_buffer_size: self.max_buffer_size,
        };
        let handle = tokio::spawn(async move {
            // Nothing sends a flush for a packaged accumulator, so
            // flushes come from the timer / size threshold. Hold `flush_tx` for
            // the runtime's lifetime so `flush_rx` stays open (its select arm
            // simply never fires) rather than closing and busy-spinning.
            let _flush_tx = flush_tx;
            batch_accumulator_runtime(
                JsonListBatchAccumulator,
                ctx,
                socket_rx,
                flush_rx,
                batch_cfg,
            )
            .await;
        });
        (socket_tx, handle)
    }
}

/// Reads the `flush_interval` (for example, `"1s"` or `"500ms"`) and the
/// `max_buffer_size` of a batch accumulator from its config map. A key that is
/// absent or does not parse gives `None`. For the runtime, each one is an
/// optional cause of a flush.
fn batch_config_from_config(
    config: &std::collections::HashMap<String, String>,
) -> (Option<std::time::Duration>, Option<usize>) {
    let flush_interval = config
        .get("flush_interval")
        .and_then(|s| crate::packaging::parse_duration_str(s).ok());
    let max_buffer_size = config
        .get("max_buffer_size")
        .and_then(|s| s.parse::<usize>().ok());
    (flush_interval, max_buffer_size)
}

/// The poll closure of a packaged polling accumulator. The runtime calls it at
/// each interval. It gives `Some(json_bytes)` to send a boundary, or `None` to
/// send nothing. The closure does the blocking work itself, which can take
/// the GIL. Cloacina runs it with `spawn_blocking`, away from the async
/// executor.
///
/// For a Python package, the Python layer gives these closures.
/// Each one wraps the registered Python poll function, in process. For a Rust
/// package, the closure calls the package library
/// ([`LoadedGraphPlugin::poll_closure`], CLOACINA-T-1378).
pub type PollClosure = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;

/// Who loads a polling accumulator (CLOACINA-T-1741). Each tenant of a process
/// can have a polling accumulator of one name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccumulatorOwner<'a> {
    /// The tenant of the load. `None` when the caller names no tenant.
    pub tenant_id: Option<&'a str>,
    /// The name of the package. `None` for a load outside a package.
    pub package: Option<&'a str>,
}

/// Finds the poll closure of a polling accumulator by name, or gives `None`
/// for an unknown name.
type PollingClosureBuilder = Box<dyn Fn(&str) -> Option<PollClosure> + Send + Sync>;

/// A [`PollingClosureBuilder`] that also gets the owner of the accumulator.
type OwnedPollingClosureBuilder =
    Box<dyn Fn(AccumulatorOwner<'_>, &str) -> Option<PollClosure> + Send + Sync>;

static POLLING_CLOSURE_BUILDER: std::sync::OnceLock<OwnedPollingClosureBuilder> =
    std::sync::OnceLock::new();

/// Sets the function that finds the poll closure of a packaged polling
/// accumulator. The function gets the name only: when two tenants can have an
/// accumulator of one name, use [`register_polling_accumulator_builder_in`].
/// The two functions set the same thing.
pub fn register_polling_accumulator_builder(builder: PollingClosureBuilder) {
    register_polling_accumulator_builder_in(Box::new(move |_, name| builder(name)));
}

/// Sets the function that finds the poll closure of a packaged polling
/// accumulator, from its owner and its name (CLOACINA-T-1741). The first call
/// wins, and a later call has no effect. The Python extension calls it when its
/// module loads. So a packaged polling accumulator calls its Python poll
/// function at the set interval. A polling accumulator of a Rust package does
/// not use it: its poll function is in the package library (CLOACINA-T-1378).
pub fn register_polling_accumulator_builder_in(builder: OwnedPollingClosureBuilder) {
    let _ = POLLING_CLOSURE_BUILDER.set(builder);
}

/// A [`PollingAccumulator`] that calls a given [`PollClosure`] (a Python poll
/// function, or a poll in a Rust package library). `poll()` runs the closure
/// on a blocking thread. So the GIL work never blocks the async executor.
/// `PythonTriggerWrapper` does the same for poll triggers.
struct ClosurePollingAccumulator {
    poll_fn: PollClosure,
    interval: std::time::Duration,
    /// CLOACINA-T-1378: how long the accumulator waits for one poll of a
    /// Rust package. `None`: no limit (a Python poll function).
    limit: Option<std::time::Duration>,
    /// A poll that passed the limit and has not returned yet.
    running: Arc<std::sync::atomic::AtomicBool>,
    name: String,
}

/// How long after the time limit of a poll the host still waits for the answer
/// of the package. The package ends a poll at the limit by itself, and says
/// so.
const POLL_LIMIT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

#[async_trait::async_trait]
impl crate::accumulator::PollingAccumulator for ClosurePollingAccumulator {
    type Output = Vec<u8>;

    async fn poll(&mut self) -> Option<Vec<u8>> {
        use std::sync::atomic::Ordering;
        // One poll at a time, also when a poll that passed its limit did not
        // return: this interval polls nothing.
        if self.running.swap(true, Ordering::AcqRel) {
            tracing::warn!(
                accumulator = %self.name,
                "the poll before has not returned; no poll in this interval"
            );
            return None;
        }
        let f = self.poll_fn.clone();
        let running = self.running.clone();
        let call = tokio::task::spawn_blocking(move || {
            let polled = f();
            running.store(false, Ordering::Release);
            polled
        });
        let joined = match self.limit {
            None => call.await,
            Some(limit) => match tokio::time::timeout(limit + POLL_LIMIT_GRACE, call).await {
                Ok(joined) => joined,
                Err(_) => {
                    tracing::warn!(
                        accumulator = %self.name,
                        "the poll passed its time limit of {limit:?} and did not return; \
                         it gives no value"
                    );
                    return None;
                }
            },
        };
        match joined {
            Ok(polled) => polled,
            Err(_) => {
                // The closure panicked before it cleared the mark.
                self.running.store(false, Ordering::Release);
                None
            }
        }
    }

    fn interval(&self) -> std::time::Duration {
        self.interval
    }
}

/// The factory of a packaged polling accumulator. It holds the poll closure of
/// its accumulator, and runs `polling_accumulator_runtime` at the set
/// interval.
pub(crate) struct PollingAccumulatorFactory {
    interval: std::time::Duration,
    poll_fn: PollClosure,
    /// CLOACINA-T-1378: the time limit of one poll in the library of a Rust
    /// package. `None`: a Python poll function, which has no limit.
    limit: Option<std::time::Duration>,
}

impl PollingAccumulatorFactory {
    /// The factory of the polling accumulator `name`. It finds the poll
    /// function now (CLOACINA-T-1397), so a load fails when there is none.
    /// With `library` (a Rust package, CLOACINA-T-1378), each poll runs in it,
    /// for at most the `timeout` of `config`. With `None`, the poll function
    /// comes from the registered resolver (the Python extension), for `owner`.
    pub(crate) fn for_accumulator(
        owner: AccumulatorOwner<'_>,
        name: &str,
        config: &std::collections::HashMap<String, String>,
        library: Option<&Arc<LoadedGraphPlugin>>,
    ) -> Result<Self, String> {
        let interval = polling_interval_from_config(config);
        match library {
            Some(library) => {
                let limit = polling_limit_from_config(config);
                Ok(Self {
                    interval,
                    poll_fn: library.poll_closure(name, limit)?,
                    limit: Some(limit),
                })
            }
            None => {
                let poll_fn = POLLING_CLOSURE_BUILDER
                    .get()
                    .and_then(|builder| builder(owner, name))
                    .ok_or_else(|| {
                        format!(
                            "polling accumulator '{name}' has no poll function: no package \
                             library is open for it, and no Python function with \
                             `@cloaca.polling_accumulator` has this name"
                        )
                    })?;
                Ok(Self {
                    interval,
                    poll_fn,
                    limit: None,
                })
            }
        }
    }
}

impl AccumulatorFactory for PollingAccumulatorFactory {
    fn boundary_is_json(&self) -> bool {
        true
    }

    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(1024);

        let checkpoint = config.dal.map(|dal| {
            crate::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
        });
        let sender = BoundarySender::with_freshness(
            boundary_tx,
            SourceName::new(&name),
            config.freshness.clone(),
        )
        .with_value_limit(config.value_max_bytes);
        let ctx = AccumulatorContext {
            output: sender,
            name: name.clone(),
            shutdown: shutdown_rx,
            checkpoint,
            health: config.health_tx,
        };
        let poller = ClosurePollingAccumulator {
            poll_fn: self.poll_fn.clone(),
            interval: self.interval,
            limit: self.limit,
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            name: name.clone(),
        };
        let handle = tokio::spawn(crate::accumulator::polling_accumulator_runtime(
            poller, ctx, socket_rx,
        ));
        (socket_tx, handle)
    }
}

/// Reads the `interval` of a polling accumulator (for example, `"2s"`) from
/// its config. The default is 5 s when the key is absent or does not parse.
fn polling_interval_from_config(
    config: &std::collections::HashMap<String, String>,
) -> std::time::Duration {
    config
        .get("interval")
        .and_then(|s| crate::packaging::parse_duration_str(s).ok())
        .unwrap_or_else(|| std::time::Duration::from_secs(5))
}

/// The time limit of one poll when the accumulator sets no `timeout`
/// (CLOACINA-T-1378): as for a member trigger's poll.
pub(crate) const DEFAULT_ACCUMULATOR_POLL_LIMIT: std::time::Duration =
    std::time::Duration::from_secs(60);

/// The time limit of one poll of a polling accumulator: its `timeout` (for
/// example, `"10s"`), else [`DEFAULT_ACCUMULATOR_POLL_LIMIT`]. A limit of zero,
/// or one that does not parse, gives the default.
fn polling_limit_from_config(
    config: &std::collections::HashMap<String, String>,
) -> std::time::Duration {
    config
        .get("timeout")
        .and_then(|s| crate::packaging::parse_duration_str(s).ok())
        .filter(|limit| !limit.is_zero())
        .unwrap_or(DEFAULT_ACCUMULATOR_POLL_LIMIT)
}

/// The accumulator types a package can declare (CLOACINA-T-1235).
pub(crate) const ACCUMULATOR_TYPES: &[&str] =
    &["passthrough", "stream", "state", "batch", "polling"];

/// Refuses an accumulator type that is not one of [`ACCUMULATOR_TYPES`]
/// (CLOACINA-T-1235). The error names the accumulator and lists the types.
pub(crate) fn check_accumulator_type(
    accumulator: &str,
    accumulator_type: &str,
) -> Result<(), String> {
    if ACCUMULATOR_TYPES.contains(&accumulator_type) {
        Ok(())
    } else {
        Err(format!(
            "accumulator '{accumulator}' has the type '{accumulator_type}', which is not an \
             accumulator type; the types are {}",
            ACCUMULATOR_TYPES.join(", ")
        ))
    }
}

/// The one place that picks the accumulator factory for the packaged path.
/// Each loader of packaged reactors resolves the same kinds here: the Python
/// runtime registration, the Rust cdylib metadata and the manifest settings.
/// An unknown type gives a WARNING and falls back to passthrough. The loaders
/// call [`check_accumulator_type`] first, so an unknown type fails there.
///
/// `provider_root` is the tree in which a `stream` accumulator with a provider
/// resolves: the directory that the reconciler made for the package that
/// declares it. `None` means that the code knows no such tree (embedded use,
/// tests, or a Python import that has the scope already). The factory then captures
/// the ambient search path when the code makes it.
///
/// `library` (CLOACINA-T-1378) is the loaded library of a Rust package: a
/// `polling` accumulator runs its poll function there. `None`: a Python
/// package, or a load that opens no library.
///
/// `owner` says whose `polling` accumulator it is, for a load with no
/// `library`.
///
/// An error when `name` is a `polling` accumulator with no poll function
/// (CLOACINA-T-1397).
fn accumulator_factory_for(
    owner: AccumulatorOwner<'_>,
    name: &str,
    acc_type: &str,
    config: &std::collections::HashMap<String, String>,
    provider_root: Option<&std::path::Path>,
    library: Option<&Arc<LoadedGraphPlugin>>,
) -> Result<Arc<dyn AccumulatorFactory>, String> {
    Ok(match acc_type {
        // CLOACINA-T-0898/T-0907: a stream accumulator's source ALWAYS comes from
        // a bundled constructor provider (`provider`/`constructor` config keys —
        // e.g. cloacina-provider-kafka). The host-compiled kafka backend is
        // gone; a declaration without a `provider` key fails LOUDLY at spawn
        // (ERROR + health Disconnected), never a silent passthrough.
        "stream" => match provider_root {
            Some(root) => Arc::new(ProviderStreamAccumulatorFactory::new_in(
                config.clone(),
                root.to_path_buf(),
            )),
            None => Arc::new(ProviderStreamAccumulatorFactory::new(config.clone())),
        },
        "state" => Arc::new(StateAccumulatorFactory::new(state_capacity_from_config(
            config,
        ))),
        "batch" => {
            let (flush_interval, max_buffer_size) = batch_config_from_config(config);
            Arc::new(BatchAccumulatorFactory::new(
                flush_interval,
                max_buffer_size,
            ))
        }
        "polling" => Arc::new(PollingAccumulatorFactory::for_accumulator(
            owner, name, config, library,
        )?),
        "passthrough" => Arc::new(PassthroughAccumulatorFactory),
        other => {
            tracing::warn!(
                accumulator_type = %other,
                "unknown accumulator type in packaged graph — falling back to \
                 passthrough (CLOACI-T-0896); firing will be per-event, not the \
                 declared behavior"
            );
            Arc::new(PassthroughAccumulatorFactory)
        }
    })
}

// ---------------------------------------------------------------------------
// CLOACINA-T-0545 M3a: dispatch reactors registered in a Runtime into a scheduler
// ---------------------------------------------------------------------------

/// Loads each reactor of `runtime` into `scheduler`, with
/// `scheduler.load_reactor_with_criteria`. A second call with the same
/// `(reactor_name, contract)` does nothing more, so a call can come again with
/// no duplicate reactor.
///
/// So a reactor declaration in any package works with no computation graph
/// in the same package. The reconciler calls this once for each package load,
/// after the loader of the language fills the reactor registry of the runtime.
/// The type and the config of each accumulator come from the manifest
/// setting, else from the authored spec of the registration, else
/// passthrough.
///
/// Gives the names of the loaded reactors (new loads and repeated loads). The
/// first error stops the call and goes to the caller: a package load fails at
/// the first error.
///
/// # Errors
/// Returns an error text when the code does not know an accumulator type, or cannot make its
/// factory.
/// Returns an error text when the scheduler cannot load a reactor.
pub async fn dispatch_runtime_reactors_into_scheduler(
    runtime: &crate::Runtime,
    scheduler: &crate::computation_graph::scheduler::ComputationGraphScheduler,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
    tenant_id: Option<String>,
) -> Result<Vec<String>, String> {
    dispatch_runtime_reactors_into_scheduler_in(
        runtime,
        scheduler,
        accumulator_overrides,
        tenant_id,
        None,
    )
    .await
}

/// [`dispatch_runtime_reactors_into_scheduler`] with an EXPLICIT provider
/// tree: the directory that the reconciler made for this package. The
/// `#[reactor(from = ..)]` constructor of the reactor and its accumulators
/// with a provider both resolve there.
pub(crate) async fn dispatch_runtime_reactors_into_scheduler_in(
    runtime: &crate::Runtime,
    scheduler: &crate::computation_graph::scheduler::ComputationGraphScheduler,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
    tenant_id: Option<String>,
    provider_root: Option<&std::path::Path>,
) -> Result<Vec<String>, String> {
    let owner = AccumulatorOwner {
        tenant_id: tenant_id.as_deref(),
        package: None,
    };
    let mut dispatched = Vec::new();
    for name in runtime.reactor_names() {
        let registration = match runtime.get_reactor(&name) {
            Some(r) => r,
            None => continue,
        };

        let accumulators: Vec<AccumulatorDeclaration> = registration
            .accumulator_names
            .iter()
            .map(|acc_name| {
                // CLOACINA-T-0839 precedence: manifest override (deployment wins)
                // → authored spec carried on the registration → passthrough.
                // The authored-spec fallback closes the gap where a
                // runtime-registered reactor's state/stream accumulators
                // silently degraded to passthrough (this site only had names).
                let (acc_type, acc_config) = match accumulator_overrides
                    .iter()
                    .find(|cfg| &cfg.name == acc_name)
                {
                    Some(cfg) => (cfg.accumulator_type.clone(), cfg.config.clone()),
                    None => match registration
                        .accumulator_specs
                        .iter()
                        .find(|spec| &spec.name == acc_name)
                    {
                        Some(spec) => (spec.accumulator_type.clone(), spec.config.clone()),
                        None => ("passthrough".to_string(), Default::default()),
                    },
                };
                // CLOACINA-T-1235: an unknown type fails the dispatch.
                check_accumulator_type(acc_name, &acc_type)
                    .map_err(|e| format!("reactor '{name}': {e}"))?;
                let factory = accumulator_factory_for(
                    owner,
                    acc_name,
                    &acc_type,
                    &acc_config,
                    provider_root,
                    None,
                )
                .map_err(|e| format!("reactor '{name}': {e}"))?;
                Ok(AccumulatorDeclaration {
                    name: acc_name.clone(),
                    factory,
                })
            })
            .collect::<Result<_, String>>()?;

        let criteria = registration.reaction_mode;
        let strategy = InputStrategy::Latest;

        scheduler
            .load_reactor_with_criteria(
                name.clone(),
                accumulators,
                criteria,
                strategy,
                tenant_id.clone(),
                vec![],
                // CLOACINA-T-0830: carry the reactor-constructor reference from the
                // runtime registration (populated by `#[reactor(from=.., …)]`)
                // into the scheduler, which resolves + installs the WASM
                // `evaluate` as the reactor's firing decider.
                registration.constructor.clone(),
                provider_root,
                // CLOACINA-T-1189: the accumulators the criteria read.
                registration.criteria_accumulators.clone(),
            )
            .await?;

        tracing::info!(reactor = %name, "package-declared reactor loaded into scheduler");
        dispatched.push(name);
    }
    Ok(dispatched)
}

/// The provider member of a packaged reactor, in the form of the scheduler
/// (CLOACINA-T-1292). Config values cross the FFI wire as JSON strings, and
/// this function parses each one back. The runtime pin is not on the wire (as
/// for task members).
pub(crate) fn reactor_constructor_ref(
    reactor: &str,
    member: &cloacina_workflow_plugin::ProviderMemberRef,
) -> Result<cloacina_computation_graph::ReactorConstructorRef, String> {
    let config = member
        .config
        .iter()
        .map(|(k, v)| {
            serde_json::from_str(v)
                .map(|value| (k.clone(), value))
                .map_err(|e| format!("reactor '{reactor}': config '{k}' is not JSON: {e}"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(cloacina_computation_graph::ReactorConstructorRef {
        from: member.from.clone(),
        constructor: member.constructor.clone(),
        config,
        grants: member.grants.clone(),
        runtime: None,
    })
}

/// Loads the reactors that a packaged Rust cdylib declares.
///
/// It reads the `Vec<ReactorPackageMetadata>` from `get_reactor_metadata` of
/// the `cloacina::package!()` shell. It adds each reactor to the
/// `ComputationGraphScheduler`. It has the shape of
/// `dispatch_runtime_reactors_into_scheduler`, which serves the Python path.
/// So the reactor step of the reconciler is the same for both languages.
///
/// `accumulator_overrides` is the `[metadata].accumulators` table of the
/// manifest. An entry for an accumulator replaces the type and the config
/// that the package declares for it.
///
/// `provider_root` is an EXPLICIT provider tree. See
/// `dispatch_runtime_reactors_into_scheduler_in`.
///
/// `graph_reactor` names the reactor that fires the graph of the package, with
/// the input strategy of the graph (CLOACINA-T-1135). That reactor loads with
/// that strategy, so the graph declaration finds the same contract. Each other
/// reactor loads with `latest`.
///
/// # Errors
/// Returns an error text when [`dispatch_package_reactors_from_library`] fails.
pub async fn dispatch_package_reactors_into_scheduler_in(
    reactor_metadata: &[cloacina_workflow_plugin::ReactorPackageMetadata],
    scheduler: &crate::computation_graph::scheduler::ComputationGraphScheduler,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
    tenant_id: Option<String>,
    provider_root: Option<&std::path::Path>,
    graph_reactor: Option<(&str, InputStrategy)>,
) -> Result<Vec<String>, String> {
    dispatch_package_reactors_from_library(
        reactor_metadata,
        scheduler,
        accumulator_overrides,
        tenant_id,
        provider_root,
        graph_reactor,
        None,
    )
    .await
}

/// Whether a reactor or the graph of a package has a polling accumulator,
/// after the accumulator settings of the manifest apply (CLOACINA-T-1378).
/// If so, the load of a Rust package opens the package library before its
/// reactors, for [`dispatch_package_reactors_from_library`].
pub fn declares_polling_accumulator(
    reactors: &[cloacina_workflow_plugin::ReactorPackageMetadata],
    graph: Option<&GraphPackageMetadata>,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
) -> bool {
    reactors
        .iter()
        .flat_map(|r| r.accumulators.iter())
        .chain(graph.iter().flat_map(|g| g.accumulators.iter()))
        .any(|acc| {
            accumulator_overrides
                .iter()
                .find(|cfg| cfg.name == acc.name)
                .map_or(acc.accumulator_type.as_str(), |cfg| {
                    cfg.accumulator_type.as_str()
                })
                == "polling"
        })
}

/// [`dispatch_package_reactors_into_scheduler_in`] for a Rust package with a
/// loaded library (CLOACINA-T-1378). A polling accumulator of a reactor runs
/// its poll function in `library`. With `None`, a polling accumulator asks the
/// registered resolver (the Python extension).
///
/// # Errors
/// Returns an error text when the code does not know an accumulator type, or cannot make its
/// factory.
/// Returns an error text when a config value of a reactor constructor is not JSON.
/// Returns an error text when the scheduler cannot load a reactor.
pub async fn dispatch_package_reactors_from_library(
    reactor_metadata: &[cloacina_workflow_plugin::ReactorPackageMetadata],
    scheduler: &crate::computation_graph::scheduler::ComputationGraphScheduler,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
    tenant_id: Option<String>,
    provider_root: Option<&std::path::Path>,
    graph_reactor: Option<(&str, InputStrategy)>,
    library: Option<&Arc<LoadedGraphPlugin>>,
) -> Result<Vec<String>, String> {
    use cloacina_computation_graph::ReactionMode;

    let mut dispatched = Vec::new();
    for meta in reactor_metadata {
        // CLOACINA-T-1235: an unknown accumulator type fails the dispatch,
        // in place of a passthrough accumulator.
        for acc in &meta.accumulators {
            let acc_type = accumulator_overrides
                .iter()
                .find(|cfg| cfg.name == acc.name)
                .map_or(acc.accumulator_type.as_str(), |cfg| {
                    cfg.accumulator_type.as_str()
                });
            check_accumulator_type(&acc.name, acc_type)
                .map_err(|e| format!("reactor '{}': {e}", meta.name))?;
        }
        let owner = AccumulatorOwner {
            tenant_id: tenant_id.as_deref(),
            package: Some(&meta.package_name),
        };
        let accumulators: Vec<AccumulatorDeclaration> = meta
            .accumulators
            .iter()
            .map(|acc| {
                let (acc_type, config) = match accumulator_overrides
                    .iter()
                    .find(|cfg| cfg.name == acc.name)
                {
                    Some(setting) => (&setting.accumulator_type, &setting.config),
                    None => (&acc.accumulator_type, &acc.config),
                };
                // CLOACINA-T-1397: a polling accumulator with no poll
                // function fails the dispatch.
                let factory = accumulator_factory_for(
                    owner,
                    &acc.name,
                    acc_type,
                    config,
                    provider_root,
                    library,
                )
                .map_err(|e| {
                    format!(
                        "reactor '{}' of package '{}': {e}",
                        meta.name, meta.package_name
                    )
                })?;
                Ok(AccumulatorDeclaration {
                    name: acc.name.clone(),
                    factory,
                })
            })
            .collect::<Result<_, String>>()?;

        let criteria = match meta.reaction_mode.as_str() {
            "when_all" => ReactionMode::WhenAll,
            _ => ReactionMode::WhenAny,
        };
        let strategy = match &graph_reactor {
            Some((name, strategy)) if *name == meta.name => strategy.clone(),
            _ => InputStrategy::Latest,
        };
        let constructor = meta
            .member
            .as_ref()
            .map(|m| reactor_constructor_ref(&meta.name, m))
            .transpose()?;

        scheduler
            .load_reactor_with_criteria(
                meta.name.clone(),
                accumulators,
                criteria,
                strategy,
                tenant_id.clone(),
                vec![],
                // CLOACINA-T-1292: the provider member that decides when the
                // reactor fires, resolved against this package's staged
                // providers. With none, the declared criteria decide.
                constructor,
                provider_root,
                // CLOACINA-T-1189: the accumulators the criteria read.
                meta.criteria_accumulators.clone(),
            )
            .await?;

        tracing::info!(
            reactor = %meta.name,
            package = %meta.package_name,
            "package-declared reactor loaded into scheduler (via get_reactor_metadata)"
        );
        dispatched.push(meta.name.clone());
    }
    Ok(dispatched)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_workflow_plugin::AccumulatorDeclarationEntry;

    /// CLOACINA-T-1378: a poll that does not return within its limit gives no
    /// value. The interval after it polls nothing while that poll still runs.
    /// When it has returned, the next poll gives a value.
    #[tokio::test]
    async fn a_poll_past_its_limit_gives_nothing_and_a_later_poll_gives_a_value() {
        use crate::accumulator::PollingAccumulator;
        use std::sync::atomic::{AtomicU32, Ordering};

        let calls = Arc::new(AtomicU32::new(0));
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let poll_fn: PollClosure = {
            let calls = calls.clone();
            let release = release.clone();
            Arc::new(move || {
                let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                if call == 1 {
                    while !release.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
                Some(format!("{call}").into_bytes())
            })
        };
        let mut poller = ClosurePollingAccumulator {
            poll_fn,
            interval: std::time::Duration::from_millis(50),
            limit: Some(std::time::Duration::from_millis(50)),
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            name: "slow".to_string(),
        };

        let started = std::time::Instant::now();
        assert_eq!(poller.poll().await, None, "the first poll passes its limit");
        assert!(started.elapsed() < POLL_LIMIT_GRACE + std::time::Duration::from_secs(2));
        assert_eq!(poller.poll().await, None, "the first poll still runs");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "no second call while it runs"
        );

        release.store(true, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while poller.running.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "the first poll returned"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(poller.poll().await, Some(b"2".to_vec()));
    }

    /// CLOACINA-T-1378: a poll closure that panics gives no value, and the
    /// next poll runs.
    #[tokio::test]
    async fn a_poll_closure_that_panics_gives_nothing_and_the_next_poll_runs() {
        use crate::accumulator::PollingAccumulator;
        use std::sync::atomic::{AtomicU32, Ordering};

        let calls = Arc::new(AtomicU32::new(0));
        let poll_fn: PollClosure = {
            let calls = calls.clone();
            Arc::new(move || {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    panic!("the first poll fails");
                }
                Some(b"ok".to_vec())
            })
        };
        let mut poller = ClosurePollingAccumulator {
            poll_fn,
            interval: std::time::Duration::from_millis(50),
            limit: None,
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            name: "flaky".to_string(),
        };
        assert_eq!(poller.poll().await, None);
        assert_eq!(poller.poll().await, Some(b"ok".to_vec()));
    }

    /// CLOACINA-T-1378: the time limit of a poll is the `timeout` of the
    /// accumulator, else 60 seconds.
    #[test]
    fn the_poll_limit_is_the_timeout_of_the_config_or_60_seconds() {
        let config = |timeout: Option<&str>| -> std::collections::HashMap<String, String> {
            timeout
                .map(|t| ("timeout".to_string(), t.to_string()))
                .into_iter()
                .collect()
        };
        let secs = std::time::Duration::from_secs;
        assert_eq!(polling_limit_from_config(&config(None)), secs(60));
        assert_eq!(polling_limit_from_config(&config(Some("10s"))), secs(10));
        assert_eq!(
            polling_limit_from_config(&config(Some("300ms"))),
            std::time::Duration::from_millis(300)
        );
        assert_eq!(polling_limit_from_config(&config(Some("0s"))), secs(60));
        assert_eq!(polling_limit_from_config(&config(Some("soon"))), secs(60));
    }

    /// CLOACINA-T-1378: the check finds a polling accumulator of a reactor or
    /// of the graph, after the accumulator settings of the manifest apply.
    #[test]
    fn a_polling_accumulator_is_found_with_the_manifest_settings_applied() {
        let acc = |name: &str, kind: &str| AccumulatorDeclarationEntry {
            name: name.to_string(),
            accumulator_type: kind.to_string(),
            config: Default::default(),
        };
        let reactor = |accumulators| cloacina_workflow_plugin::ReactorPackageMetadata {
            name: "rx".to_string(),
            package_name: "pkg".to_string(),
            reaction_mode: "when_any".to_string(),
            accumulators,
            criteria_accumulators: vec![],
            member: None,
        };
        let setting = |name: &str, kind: &str| cloacina_workflow_plugin::types::AccumulatorConfig {
            name: name.to_string(),
            accumulator_type: kind.to_string(),
            config: Default::default(),
        };
        let plain = [reactor(vec![acc("a", "passthrough")])];
        let polling = [reactor(vec![acc("a", "passthrough"), acc("p", "polling")])];
        assert!(!declares_polling_accumulator(&plain, None, &[]));
        assert!(declares_polling_accumulator(&polling, None, &[]));
        assert!(declares_polling_accumulator(
            &plain,
            None,
            &[setting("a", "polling")]
        ));
        assert!(!declares_polling_accumulator(
            &polling,
            None,
            &[setting("p", "passthrough")]
        ));
        let graph = GraphPackageMetadata {
            graph_name: "g".to_string(),
            package_name: "pkg".to_string(),
            reaction_mode: "when_any".to_string(),
            input_strategy: "latest".to_string(),
            accumulators: vec![acc("p", "polling")],
            trigger_reactor: None,
            graph_data_json: None,
        };
        assert!(declares_polling_accumulator(&[], Some(&graph), &[]));
    }

    /// CLOACINA-T-1397: a library with no poll method, and an accumulator
    /// the library does not declare as polling, have no poll function. The
    /// reason names the accumulator and what is missing.
    #[test]
    fn a_library_with_no_poll_function_for_an_accumulator_says_what_is_missing() {
        let declared = ["rates".to_string()];
        assert_eq!(missing_poll_function("rates", true, &declared), None);

        let old_library = missing_poll_function("rates", false, &declared).expect("no method");
        assert!(old_library.contains("'rates'"), "{old_library}");
        assert!(
            old_library.contains("no method `invoke_accumulator_poll`"),
            "{old_library}"
        );
        assert!(
            old_library.contains("build the package again"),
            "{old_library}"
        );

        let not_declared = missing_poll_function("plain", true, &declared).expect("not declared");
        assert!(not_declared.contains("'plain'"), "{not_declared}");
        assert!(
            not_declared.contains("`#[polling_accumulator]`"),
            "{not_declared}"
        );
    }

    /// CLOACINA-T-1397: a polling accumulator with no package library and no
    /// registered poll function fails, with its name, when the code makes its
    /// factory. Before, it loaded and gave no value.
    #[test]
    fn a_polling_accumulator_with_no_poll_function_has_no_factory() {
        let error = accumulator_factory_for(
            AccumulatorOwner::default(),
            "rates_without_a_function",
            "polling",
            &Default::default(),
            None,
            None,
        )
        .err()
        .expect("no poll function");
        assert!(error.contains("'rates_without_a_function'"), "{error}");
        assert!(error.contains("has no poll function"), "{error}");
    }

    /// CLOACINA-T-1397: the code refuses the declaration of a graph with such
    /// an accumulator, and names the graph, the package and the accumulator.
    #[test]
    fn a_graph_with_a_polling_accumulator_and_no_poll_function_has_no_declaration() {
        let meta = GraphPackageMetadata {
            graph_name: "rates_graph".to_string(),
            package_name: "rates-package".to_string(),
            reaction_mode: "when_any".to_string(),
            input_strategy: "latest".to_string(),
            accumulators: vec![AccumulatorDeclarationEntry {
                name: "rates_without_a_function".to_string(),
                accumulator_type: "polling".to_string(),
                config: Default::default(),
            }],
            trigger_reactor: None,
            graph_data_json: None,
        };
        let error = build_declaration_from_ffi(&meta, vec![])
            .err()
            .expect("no poll function");
        for part in [
            "'rates_graph'",
            "'rates-package'",
            "'rates_without_a_function'",
            "has no poll function",
        ] {
            assert!(error.contains(part), "{part} is not in: {error}");
        }
    }

    /// CLOACINA-T-1397: a reactor of a package with such an accumulator does
    /// not load. The error names the package, the reactor and the
    /// accumulator. Before, the reactor loaded and never fired.
    #[tokio::test]
    async fn a_reactor_with_a_polling_accumulator_and_no_poll_function_is_not_loaded() {
        let reactor = cloacina_workflow_plugin::ReactorPackageMetadata {
            name: "rates_rx".to_string(),
            package_name: "rates-package".to_string(),
            reaction_mode: "when_any".to_string(),
            accumulators: vec![AccumulatorDeclarationEntry {
                name: "rates_without_a_function".to_string(),
                accumulator_type: "passthrough".to_string(),
                config: Default::default(),
            }],
            criteria_accumulators: vec![],
            member: None,
        };
        // The manifest makes the accumulator `polling`.
        let setting = cloacina_workflow_plugin::types::AccumulatorConfig {
            name: "rates_without_a_function".to_string(),
            accumulator_type: "polling".to_string(),
            config: Default::default(),
        };
        let scheduler = crate::computation_graph::scheduler::ComputationGraphScheduler::new(
            crate::reactor::endpoints::EndpointRegistry::new(),
        );
        let error = dispatch_package_reactors_into_scheduler_in(
            std::slice::from_ref(&reactor),
            &scheduler,
            &[setting],
            None,
            None,
            None,
        )
        .await
        .expect_err("no poll function");
        for part in [
            "'rates_rx'",
            "'rates-package'",
            "'rates_without_a_function'",
            "has no poll function",
        ] {
            assert!(error.contains(part), "{part} is not in: {error}");
        }
        assert!(scheduler.list_reactors().await.is_empty());
    }

    #[test]
    fn test_build_declaration_from_ffi_metadata() {
        let meta = GraphPackageMetadata {
            graph_name: "test_graph".to_string(),
            package_name: "test-pkg".to_string(),
            reaction_mode: "when_any".to_string(),
            input_strategy: "latest".to_string(),
            accumulators: vec![
                AccumulatorDeclarationEntry {
                    name: "alpha".to_string(),
                    accumulator_type: "passthrough".to_string(),
                    config: HashMap::new(),
                },
                AccumulatorDeclarationEntry {
                    name: "beta".to_string(),
                    accumulator_type: "stream".to_string(),
                    config: [("topic".to_string(), "test.topic".to_string())]
                        .into_iter()
                        .collect(),
                },
            ],
            trigger_reactor: None,
            graph_data_json: None,
        };

        let decl = build_declaration_from_ffi(&meta, vec![0u8; 100]).expect("a declaration");

        assert_eq!(decl.name, "test_graph");
        assert_eq!(decl.accumulators.len(), 2);
        assert_eq!(decl.accumulators[0].name, "alpha");
        assert_eq!(decl.accumulators[1].name, "beta");
    }

    #[test]
    fn test_reaction_mode_parsing() {
        let meta_any = GraphPackageMetadata {
            graph_name: "g".to_string(),
            package_name: "p".to_string(),
            reaction_mode: "when_any".to_string(),
            input_strategy: "latest".to_string(),
            accumulators: vec![],
            trigger_reactor: None,
            graph_data_json: None,
        };
        let decl_any = build_declaration_from_ffi(&meta_any, vec![]).expect("a declaration");
        assert!(matches!(decl_any.reactor.criteria, ReactionMode::WhenAny));

        let meta_all = GraphPackageMetadata {
            graph_name: "g".to_string(),
            package_name: "p".to_string(),
            reaction_mode: "when_all".to_string(),
            input_strategy: "sequential".to_string(),
            accumulators: vec![],
            trigger_reactor: None,
            graph_data_json: None,
        };
        let decl_all = build_declaration_from_ffi(&meta_all, vec![]).expect("a declaration");
        assert!(matches!(decl_all.reactor.criteria, ReactionMode::WhenAll));
        assert!(matches!(
            decl_all.reactor.strategy,
            InputStrategy::Sequential
        ));
    }
}

/// CLOACINA-T-1381: when the reactor loads, the host refuses a stream source
/// with `commit = "auto"`, if the host stores events at a checkpoint only (a
/// graph runner). The host does not open the provider: the refusal is the
/// host's own.
#[cfg(test)]
mod commit_mode_tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use cloacina_computation_graph::{CompiledGraphFn, GraphResult, InputCache};

    use super::ProviderStreamAccumulatorFactory;
    use crate::computation_graph::scheduler::{
        AccumulatorDeclaration, AccumulatorFactory, ComputationGraphDeclaration,
        ComputationGraphScheduler, ReactorDeclaration,
    };
    use crate::reactor::endpoints::EndpointRegistry;
    use crate::reactor::runtime::{InputStrategy, ReactionMode};
    use crate::reactor::state_store::MemoryStateStore;

    fn factory(commit: Option<&str>) -> ProviderStreamAccumulatorFactory {
        let mut config: HashMap<String, String> = [
            ("provider", "cloacina-provider-kafka"),
            ("constructor", "kafka_source"),
            ("broker", "localhost:9092"),
            ("topic", "orders"),
            ("group", "orders-group"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        if let Some(commit) = commit {
            config.insert("commit".to_string(), commit.to_string());
        }
        ProviderStreamAccumulatorFactory::new_in(config, std::env::temp_dir().join("no-providers"))
    }

    fn declaration(commit: Option<&str>) -> ComputationGraphDeclaration {
        let graph_fn: CompiledGraphFn =
            Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));
        ComputationGraphDeclaration {
            name: "orders_graph".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: "orders".to_string(),
                factory: Arc::new(factory(commit)),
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
        }
    }

    /// A scheduler, as the worker of a graph runner makes it.
    fn runner() -> ComputationGraphScheduler {
        ComputationGraphScheduler::new(EndpointRegistry::new())
            .with_state_store(MemoryStateStore::new().into(), None)
    }

    #[test]
    fn the_factory_gives_the_declared_commit_mode() {
        assert_eq!(factory(None).commit_mode(), None);
        assert_eq!(factory(Some("auto")).commit_mode().as_deref(), Some("auto"));
        assert_eq!(
            factory(Some("after_stored")).commit_mode().as_deref(),
            Some("after_stored")
        );
    }

    #[tokio::test]
    async fn a_graph_runner_refuses_auto_commit_at_load_and_says_why() {
        let scheduler = runner();
        let error = scheduler
            .load_graph(declaration(Some("auto")))
            .await
            .expect_err("`auto` is refused in a graph runner");
        assert!(error.contains("accumulator 'orders'"), "{error}");
        assert!(error.contains("`commit = \"auto\"` is refused"), "{error}");
        assert!(
            error.contains("before a stored checkpoint covers its event"),
            "{error}"
        );
        assert!(error.contains("CLOACINA-A-0024"), "{error}");
        assert!(error.contains("after_stored"), "{error}");
        // Nothing of the reactor started.
        assert!(scheduler.list_reactors().await.is_empty());
        scheduler.shutdown_all().await;
    }

    #[tokio::test]
    async fn a_graph_runner_loads_the_default_and_after_stored() {
        for commit in [None, Some("after_stored")] {
            let scheduler = runner();
            scheduler
                .load_graph(declaration(commit))
                .await
                .unwrap_or_else(|e| panic!("{commit:?}: {e}"));
            assert_eq!(scheduler.list_reactors().await.len(), 1);
            scheduler.shutdown_all().await;
        }
    }

    /// With no store (embedded use) and with a database, the host refuses no
    /// mode. `auto` is the choice of the package.
    #[tokio::test]
    async fn a_host_that_stores_at_once_loads_auto_commit() {
        let scheduler = ComputationGraphScheduler::new(EndpointRegistry::new());
        scheduler
            .load_graph(declaration(Some("auto")))
            .await
            .expect("`auto` loads in embedded use");
        assert_eq!(scheduler.list_reactors().await.len(), 1);
        scheduler.shutdown_all().await;
    }
}
