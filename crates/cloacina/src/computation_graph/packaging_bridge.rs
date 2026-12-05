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

//! Bridge from FFI-loaded package metadata to ComputationGraphScheduler types.
//!
//! Converts `GraphPackageMetadata` + library data into `ComputationGraphDeclaration`
//! with `AccumulatorFactory` implementations and a `CompiledGraphFn` that calls
//! `execute_graph()` via fidius FFI.

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use cloacina_workflow_plugin::{GraphExecutionRequest, GraphPackageMetadata};

use super::accumulator::{
    AccumulatorContext, AccumulatorRuntimeConfig, BatchAccumulator, BatchAccumulatorConfig,
    BoundarySender, StateAccumulator, accumulator_runtime, batch_accumulator_runtime, flush_signal,
    state_accumulator_runtime,
};
use super::reactor::{CompiledGraphFn, InputStrategy, ReactionCriteria};
use super::scheduler::{
    AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
    ComputationGraphDeclaration, ReactorDeclaration,
};
use super::types::{GraphError, GraphResult, InputCache, SourceName};

/// A persistent handle to a loaded FFI graph plugin.
///
/// Loaded once from library bytes, kept alive for the lifetime of the graph.
/// The `PluginHandle` is behind a `Mutex` because fidius calls are synchronous
/// and must not be invoked concurrently.
pub struct LoadedGraphPlugin {
    handle: Arc<fidius_host::PluginHandle>,
    /// One `execute_graph` at a time.
    graph_call: std::sync::Mutex<()>,
    /// The accumulators the library declares as `polling`, read one time.
    polling: std::sync::OnceLock<Vec<String>>,
    // Keep the temp dir alive so the dylib file isn't deleted while loaded
    _temp_dir: tempfile::TempDir,
}

// Safety: fidius PluginHandle wraps a libloading::Library which is Send.
// We serialize access via Mutex so concurrent calls are safe.
unsafe impl Send for LoadedGraphPlugin {}
unsafe impl Sync for LoadedGraphPlugin {}

impl LoadedGraphPlugin {
    /// Load a graph plugin from library bytes. The library is written to a temp
    /// file, loaded via fidius, and kept resident for reuse.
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

    /// The poll function of the package's polling accumulator `accumulator`,
    /// as a closure for [`PollingAccumulatorFactory`] (CLOACINA-T-1378). Each
    /// call runs one poll in the package through `invoke_accumulator_poll`,
    /// with `limit` as its time limit, and returns the value as JSON bytes.
    /// A poll that fails gives `None` and a log line. The closure blocks: the
    /// polling runtime calls it on a blocking thread. A poll does not wait
    /// for a graph call of the same library.
    ///
    /// CLOACINA-T-1397: an error when the library has no poll function for
    /// `accumulator`: it has no method `invoke_accumulator_poll`, or it does
    /// not declare the accumulator with `#[polling_accumulator]`. No poll
    /// runs to find that out.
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

    /// The accumulators the library declares with `#[polling_accumulator]`:
    /// those of the type `polling` in its own reactor and graph metadata.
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

    /// Call execute_graph on the loaded plugin.
    pub fn execute_graph(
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
/// (CLOACINA-T-1397), or `None` when it has one. `has_poll_method`: the
/// library has the method `invoke_accumulator_poll`. `declared_polling`: the
/// accumulators the library declares with `#[polling_accumulator]`.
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

/// Method index constants for the version-2 `CloacinaPlugin` trait. The
/// canonical definitions live alongside the trait in
/// `cloacina-workflow-plugin`; we re-export them here so existing
/// `crate::computation_graph::packaging_bridge::METHOD_*` consumers don't
/// have to change their import paths.
pub use cloacina_workflow_plugin::{
    METHOD_EXECUTE_GRAPH, METHOD_EXECUTE_TASK, METHOD_GET_CONSTRUCTOR_METADATA,
    METHOD_GET_GRAPH_METADATA, METHOD_GET_REACTOR_METADATA, METHOD_GET_TASK_METADATA,
    METHOD_GET_TRIGGER_METADATA, METHOD_GET_TRIGGERLESS_GRAPH_METADATA,
    METHOD_INVOKE_ACCUMULATOR_POLL, METHOD_INVOKE_TRIGGER_POLL, METHOD_INVOKE_TRIGGERLESS_GRAPH,
};

/// Call `get_reactor_metadata` (method index 4) on a loaded fidius plugin.
///
/// I-0102 / T-B: this is the host-side bridge that consumes the unified
/// `cloacina::package!()` shell's reactor metadata. Plugins built before
/// trait v2 (or per-macro `_ffi` blocks emitting empty stubs) return either
/// `CallError::NotImplemented { bit }` or `Ok(vec![])` — both translate to
/// "package declares no reactors" and the reconciler skips the reactor
/// dispatch step for that package.
pub fn call_get_reactor_metadata(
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

/// Call `get_constructor_metadata` (method index 10) on a loaded fidius plugin
/// (CLOACI-T-0832). Returns the packaged workflow's declared `constructor!(...)`
/// nodes for the host to resolve + inject. Plugins built before trait v4 return
/// `CallError::NotImplemented` → `Ok(vec![])` ("package declares no constructor
/// nodes"), so older packages keep loading unchanged.
pub fn call_get_constructor_metadata(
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

/// Call `get_trigger_metadata` (method index 5) on a loaded fidius plugin.
///
/// I-0102 / T-B: same NotImplemented fallback as `call_get_reactor_metadata`.
/// The reconciler routes cron-shaped entries (cron_expression present) to the
/// cron scheduler and the rest to the runtime trigger registry.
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

/// Convert FFI graph metadata + library data into a `ComputationGraphDeclaration`
/// that the `ComputationGraphScheduler` can load.
///
/// The library is loaded once here and the handle is kept alive in the
/// `CompiledGraphFn` closure for reuse on every reactor fire.
///
/// An error when a polling accumulator of the graph has no poll function
/// (CLOACINA-T-1397).
pub fn build_declaration_from_ffi(
    graph_meta: &GraphPackageMetadata,
    library_data: Vec<u8>,
) -> Result<ComputationGraphDeclaration, String> {
    build_declaration_from_ffi_in(graph_meta, library_data, None)
}

/// [`build_declaration_from_ffi`] binding an EXPLICIT provider tree
/// (CLOACI-T-0925): `provider_root` is where the reconciler staged this
/// package's bundled providers, and every provider-backed accumulator in the
/// resulting declaration resolves there rather than against ambient state that
/// another tenant's concurrent load can re-point.
pub fn build_declaration_from_ffi_in(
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
/// library that is loaded already. Its polling accumulators poll in the same
/// library (CLOACINA-T-1378). An error when the library has no poll function
/// for one of them (CLOACINA-T-1397).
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

/// [`build_declaration_from_ffi_in`] that fails when the graph library cannot
/// be opened (CLOACINA-T-1153): the package load fails with the reason, in
/// place of a graph that fails each firing.
pub fn try_build_declaration_from_ffi_in(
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

/// Give a graph declaration the manifest's `input_strategy`, when the
/// manifest names one (CLOACINA-T-1135). A Python graph declaration is built
/// with `latest`; the in-process load and the compiler's describe child both
/// call this, so the graph runs with the strategy the stored document has.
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
        "when_all" => ReactionCriteria::WhenAll,
        _ => ReactionCriteria::WhenAny,
    };

    let strategy = input_strategy_named(&graph_meta.input_strategy);

    // Create accumulator factories from FFI metadata
    let accumulators = graph_meta
        .accumulators
        .iter()
        .map(|acc_entry| {
            let factory = accumulator_factory_for(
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
            // CLOACI-T-0830: the FFI/cdylib packaged path doesn't yet carry a
            // reactor-constructor reference through `GraphPackageMetadata`
            // (deferred — see `dispatch_package_reactors_into_scheduler`). Native
            // dirty-flag firing only for this path.
            constructor: None,
        },
        tenant_id: None, // Set by the reconciler based on package ownership
        // Propagate the explicit reactor name from the FFI metadata
        // (T-0544 M5). `Some(name)` opts the graph into shared-reactor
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

/// Execute a computation graph via FFI using the pre-loaded plugin handle.
/// Convert an [`InputCache`] snapshot into the FFI/wire cache shape
/// (source name → UTF-8 JSON string) — the same conversion the in-process FFI
/// call performs, shared with the fleet path so a dispatched firing carries an
/// agent-ready cache (CLOACI-T-0722). Boundary frames are `bincode(Vec<u8>)`
/// of raw event JSON; non-UTF-8 payloads are hex-encoded.
pub fn input_cache_to_ffi_cache(cache: &InputCache) -> Result<HashMap<String, String>, String> {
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
                // CLOACI-T-0775: keep the terminal outputs as JSON (for the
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

/// A generic passthrough accumulator factory for FFI-loaded packages.
///
/// All packaged accumulators are passthrough at the host level — they receive
/// serialized events via WebSocket/socket and forward them to the reactor.
/// The actual processing logic lives inside the FFI plugin's `execute_graph()`.
pub struct PassthroughAccumulatorFactory;

struct GenericPassthroughAccumulator;

#[async_trait::async_trait]
impl super::Accumulator for GenericPassthroughAccumulator {
    type Output = Vec<u8>;

    fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
        Some(event)
    }
}

impl AccumulatorFactory for PassthroughAccumulatorFactory {
    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(64);

        let checkpoint = config.dal.map(|dal| {
            super::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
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

/// A PROVIDER-backed stream accumulator factory (CLOACI-T-0907): the `stream`
/// accumulator's source comes from a constructor provider the package bundles
/// (e.g. `cloacina-provider-kafka`), not from host-compiled backend code.
///
/// Selected by `accumulator_factory_for` when the accumulator's config carries a
/// `provider` key:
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
/// The provider resolves from the process-wide provider search path (the
/// `providers/` tree the reconciler unpacks bundled providers into); its member's
/// `source` is driven via fidius `call_streaming` and drained onto the boundary
/// channel by `ProviderStreamSource` (T-0904). Load failure is LOUD: an ERROR log
/// + health `Disconnected` — never a silent passthrough (CLOACI-T-0898 item 3).
pub struct ProviderStreamAccumulatorFactory {
    /// Full accumulator config; `provider`/`constructor` are routing keys, the
    /// rest are the member's `#[config]` values (may be `{{ VAR }}` templates).
    config: std::collections::HashMap<String, String>,
    /// The provider tree this accumulator resolves in, CAPTURED when the
    /// declaration was built (CLOACI-T-0925). The source loads from a spawned
    /// task that can run long after the load finished — and, in a shared server
    /// process, after another tenant's load re-pointed any ambient path. Binding
    /// the directory at declaration time is what keeps the resolution the owning
    /// package's own.
    provider_root: Option<std::path::PathBuf>,
}

impl ProviderStreamAccumulatorFactory {
    /// Capture the CURRENTLY-EFFECTIVE provider search path (the ambient scope
    /// installed for a package import, else the process/env/default path) as this
    /// accumulator's resolution root.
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

    /// Bind an EXPLICIT provider tree — what the reconciler staged for the package
    /// that declared this accumulator.
    pub fn new_in(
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
    /// The declared `commit` of the member's config, with its `{{ VAR }}`
    /// resolved (CLOACINA-T-1381). A value that cannot be resolved gives
    /// `None` here; the start of the source then fails with the variable.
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
            super::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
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
        // CLOACI-T-0925: the root bound at declaration time, moved into the
        // spawned task so the resolution below reads no shared state.
        #[cfg_attr(not(feature = "constructors-wasm"), allow(unused_variables))]
        let provider_root = self.provider_root.clone();

        #[cfg(feature = "constructors-wasm")]
        let handle = tokio::spawn(async move {
            // CLOACI-T-0898: the host-compiled kafka backend is gone — a stream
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
                    let _ = tx.send(super::accumulator::AccumulatorHealth::Disconnected);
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
                            let _ = tx.send(super::accumulator::AccumulatorHealth::Disconnected);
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
                    super::accumulator::accumulator_runtime_with_source(
                        GenericPassthroughAccumulator,
                        ctx,
                        socket_rx,
                        AccumulatorRuntimeConfig::default(),
                        source,
                    )
                    .await;
                }
                Err(e) => {
                    // LOUD failure (T-0898 item 3): the reactor will see this
                    // accumulator as Disconnected instead of silently running a
                    // passthrough that never fires.
                    tracing::error!(
                        accumulator = %name,
                        provider = %provider,
                        constructor = %constructor,
                        "provider stream accumulator FAILED to load: {e}"
                    );
                    if let Some(tx) = &health_tx {
                        let _ = tx.send(super::accumulator::AccumulatorHealth::Disconnected);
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

/// A state-backed accumulator factory for FFI-loaded / Python packages.
///
/// Spawns `state_accumulator_runtime::<serde_json::Value>` with a bounded
/// `VecDeque` of the given capacity. This is the host-side wiring for
/// `@cloaca.state_accumulator(capacity=N)` (and Rust's
/// `#[state_accumulator(capacity=…)]`): values pushed over the socket are
/// buffered, persisted to the DAL on every write, and the full list is emitted
/// back as the boundary so the graph can feed its own state on the next fire.
///
/// Capacity semantics (see `StateAccumulator`):
/// - `> 0`: bounded — evicts oldest when at capacity
/// - `< 0`: unbounded — grows without limit
/// - `0`:  write-only sink — no history emitted back
pub struct StateAccumulatorFactory {
    capacity: i32,
}

impl StateAccumulatorFactory {
    pub fn new(capacity: i32) -> Self {
        Self { capacity }
    }
}

impl AccumulatorFactory for StateAccumulatorFactory {
    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(1024);

        let checkpoint = config.dal.map(|dal| {
            super::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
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

/// Parse a state accumulator's capacity from its String-keyed config map.
/// Defaults to `0` (write-only sink) when absent or unparsable.
fn state_capacity_from_config(config: &std::collections::HashMap<String, String>) -> i32 {
    config
        .get("capacity")
        .and_then(|c| c.parse::<i32>().ok())
        .unwrap_or(0)
}

/// A generic, list-collecting batch accumulator for the packaged path
/// (CLOACI-T-0896). Socket events arrive as JSON bytes (the same wire the
/// passthrough/state accumulators receive); on flush we emit the whole batch as
/// a JSON array, so the boundary matches the shape the FFI cache expects
/// (`bincode(Vec<u8>)` of JSON — see `input_cache_to_ffi_cache`). This mirrors
/// what `state_window_frame` does for the state accumulator.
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

/// Packaged batch-accumulator factory (CLOACI-T-0896): buffers socket events and
/// flushes the whole buffer as one boundary on the flush interval or when the
/// buffer fills. Mirrors `StateAccumulatorFactory` — socket-driven, so it fits
/// the existing spawn contract without any FFI change.
pub struct BatchAccumulatorFactory {
    flush_interval: Option<std::time::Duration>,
    max_buffer_size: Option<usize>,
}

impl BatchAccumulatorFactory {
    pub fn new(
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
            super::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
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

/// Parse a batch accumulator's `flush_interval` (e.g. `"1s"`, `"500ms"`) and
/// `max_buffer_size` from its String-keyed config map. Absent/unparsable →
/// `None` (the runtime treats each as an optional flush trigger).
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

/// Central accumulator-factory dispatch for the packaged path (CLOACI-T-0896).
/// Every packaged-reactor loader (Python runtime registration, Rust cdylib
/// metadata, manifest overrides) resolves the same set of kinds here, and an
/// unknown type WARNs loudly + falls back to passthrough instead of silently
/// degrading — the whole point of T-0896.
/// A poll closure for a packaged polling accumulator: invoked on each interval,
/// it returns `Some(json_bytes)` to emit a boundary or `None` to skip. The
/// closure does the blocking, GIL-taking work itself — cloacina runs it via
/// `spawn_blocking` off the async executor. The Python layer supplies these
/// for a Python package (each wraps the registered Python poll fn, which lives
/// in-process; CLOACI-T-0896). For a Rust package the closure calls the
/// package library ([`LoadedGraphPlugin::poll_closure`], CLOACINA-T-1378).
pub type PollClosure = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;

/// Resolves the poll closure for a polling accumulator by name (returns `None`
/// when the name isn't registered). Installed once by the Python extension.
type PollingClosureBuilder = Box<dyn Fn(&str) -> Option<PollClosure> + Send + Sync>;

static POLLING_CLOSURE_BUILDER: std::sync::OnceLock<PollingClosureBuilder> =
    std::sync::OnceLock::new();

/// Register the polling-accumulator poll-closure resolver for the packaged path
/// (CLOACI-T-0896). Idempotent — the first registration wins. The Python
/// extension calls this at module install so a packaged polling accumulator
/// drives its Python poll fn on the configured interval. A polling accumulator
/// of a Rust package does not use it: its poll function is in the package
/// library (CLOACINA-T-1378).
pub fn register_polling_accumulator_builder(builder: PollingClosureBuilder) {
    let _ = POLLING_CLOSURE_BUILDER.set(builder);
}

/// A [`PollingAccumulator`] driven by an injected [`PollClosure`] (the Python
/// poll fn). `poll()` runs the closure on a blocking thread so the GIL work
/// never blocks the async executor — the same discipline `PythonTriggerWrapper`
/// uses for poll triggers. (CLOACI-T-0896)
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

/// How long after the time limit of a poll the host still waits for the
/// package's answer: the package ends a poll at the limit by itself, and
/// says so.
const POLL_LIMIT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

#[async_trait::async_trait]
impl super::accumulator::PollingAccumulator for ClosurePollingAccumulator {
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

/// Packaged polling-accumulator factory (CLOACI-T-0896). It holds the poll
/// closure of its accumulator and runs `polling_accumulator_runtime` on the
/// configured interval.
pub struct PollingAccumulatorFactory {
    interval: std::time::Duration,
    poll_fn: PollClosure,
    /// CLOACINA-T-1378: the time limit of one poll in the library of a Rust
    /// package. `None`: a Python poll function, which has no limit.
    limit: Option<std::time::Duration>,
}

impl PollingAccumulatorFactory {
    /// The factory of the polling accumulator `name`, with the poll function
    /// found now (CLOACINA-T-1397), so a load fails when there is none. With
    /// `library` (a Rust package, CLOACINA-T-1378) each poll runs in it, for
    /// at most the `timeout` of `config`. With `None` the poll function comes
    /// from the registered resolver (the Python extension).
    pub fn for_accumulator(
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
                    .and_then(|builder| builder(name))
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
    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(1024);

        let checkpoint = config.dal.map(|dal| {
            super::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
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
        let handle = tokio::spawn(super::accumulator::polling_accumulator_runtime(
            poller, ctx, socket_rx,
        ));
        (socket_tx, handle)
    }
}

/// Parse a polling accumulator's `interval` (e.g. `"2s"`) from config; defaults
/// to 5s when absent/unparsable.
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
pub const DEFAULT_ACCUMULATOR_POLL_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// The time limit of one poll of a polling accumulator: its `timeout` (e.g.
/// `"10s"`), else [`DEFAULT_ACCUMULATOR_POLL_LIMIT`]. A limit of zero or one
/// that cannot be read gives the default.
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
pub const ACCUMULATOR_TYPES: &[&str] = &["passthrough", "stream", "state", "batch", "polling"];

/// Refuse an accumulator type that is not one of [`ACCUMULATOR_TYPES`]
/// (CLOACINA-T-1235). The error names the accumulator and lists the types.
pub fn check_accumulator_type(accumulator: &str, accumulator_type: &str) -> Result<(), String> {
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

/// `provider_root` (CLOACI-T-0925) is the tree a provider-backed `stream`
/// accumulator resolves in — the directory the reconciler staged for the package
/// that declared it. `None` = no staged tree known (embedded, tests, or a Python
/// import that already has the scope installed), in which case the factory
/// captures the ambient search path at construction.
///
/// `library` (CLOACINA-T-1378) is the loaded library of a Rust package: a
/// `polling` accumulator runs its poll function there. `None`: a Python
/// package, or a load that opens no library.
///
/// An error when `name` is a `polling` accumulator with no poll function
/// (CLOACINA-T-1397).
fn accumulator_factory_for(
    name: &str,
    acc_type: &str,
    config: &std::collections::HashMap<String, String>,
    provider_root: Option<&std::path::Path>,
    library: Option<&Arc<LoadedGraphPlugin>>,
) -> Result<Arc<dyn AccumulatorFactory>, String> {
    Ok(match acc_type {
        // CLOACI-T-0898/T-0907: a stream accumulator's source ALWAYS comes from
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
            name, config, library,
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
// T-0545 M3a: dispatch reactors registered in a Runtime into a scheduler
// ---------------------------------------------------------------------------

/// Dispatch every reactor registered in `runtime` into `scheduler` via
/// `scheduler.load_reactor`. Idempotent on `(reactor_name, contract)` —
/// callable repeatedly without spawning duplicate reactors.
///
/// This is the runtime-side glue that makes a reactor declaration in any
/// package "just work" without a co-located CG subscriber. The reconciler
/// drives this once per package load, after the language-specific loader
/// has populated the runtime's reactor registry. Accumulator factories
/// come from optional `package.toml`-style overrides (passthrough/stream)
/// with passthrough as the default.
///
/// Returns the names of reactors that were dispatched (newly loaded plus
/// idempotent re-loads). Errors short-circuit and surface to the caller —
/// package loading is fail-fast under the I-0101 lifecycle model.
pub async fn dispatch_runtime_reactors_into_scheduler(
    runtime: &crate::Runtime,
    scheduler: &super::scheduler::ComputationGraphScheduler,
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

/// [`dispatch_runtime_reactors_into_scheduler`] binding an EXPLICIT provider tree
/// (CLOACI-T-0925) — the directory the reconciler staged for this package. Both
/// the reactor's own `#[reactor(from = ..)]` constructor and its provider-backed
/// accumulators resolve there.
pub async fn dispatch_runtime_reactors_into_scheduler_in(
    runtime: &crate::Runtime,
    scheduler: &super::scheduler::ComputationGraphScheduler,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
    tenant_id: Option<String>,
    provider_root: Option<&std::path::Path>,
) -> Result<Vec<String>, String> {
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
                // CLOACI-T-0839 precedence: manifest override (deployment wins)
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
                let factory =
                    accumulator_factory_for(acc_name, &acc_type, &acc_config, provider_root, None)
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
                // CLOACI-T-0830: carry the reactor-constructor reference from the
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

/// Dispatch reactors declared by a packaged Rust cdylib (T-B / I-0102).
///
/// Consumes `Vec<ReactorPackageMetadata>` produced by the unified
/// `cloacina::package!()` shell's `get_reactor_metadata` and registers each
/// reactor with the `ComputationGraphScheduler`. Mirrors the shape of
/// `dispatch_runtime_reactors_into_scheduler` (which serves the Python
/// path) so the reconciler's reactor step looks identical between
/// languages.
///
/// `accumulator_overrides` is the manifest's `[metadata].accumulators`
/// table — kept as input until T-E removes manifest-side accumulator
/// overrides entirely. Today it shadows FFI-default `passthrough` with
/// `stream` configurations.
pub async fn dispatch_package_reactors_into_scheduler(
    reactor_metadata: &[cloacina_workflow_plugin::ReactorPackageMetadata],
    scheduler: &super::scheduler::ComputationGraphScheduler,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
    tenant_id: Option<String>,
) -> Result<Vec<String>, String> {
    dispatch_package_reactors_into_scheduler_in(
        reactor_metadata,
        scheduler,
        accumulator_overrides,
        tenant_id,
        None,
        None,
    )
    .await
}

/// The scheduler's form of a packaged reactor's provider member
/// (CLOACINA-T-1292). Config values cross the FFI wire as JSON strings; parse
/// each back. The runtime pin is not on the wire (as for task members).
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

/// [`dispatch_package_reactors_into_scheduler`] binding an EXPLICIT provider tree
/// (CLOACI-T-0925) — see [`dispatch_runtime_reactors_into_scheduler_in`].
///
/// `graph_reactor` names the reactor that the package's graph binds to, with
/// the graph's input strategy (CLOACINA-T-1135): that reactor loads with it,
/// so the graph's declaration finds the same contract. Each other reactor
/// loads with `latest`.
pub async fn dispatch_package_reactors_into_scheduler_in(
    reactor_metadata: &[cloacina_workflow_plugin::ReactorPackageMetadata],
    scheduler: &super::scheduler::ComputationGraphScheduler,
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
/// with the manifest's accumulator settings applied (CLOACINA-T-1378): the
/// load of a Rust package then opens the package library before its reactors,
/// for [`dispatch_package_reactors_from_library`].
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

/// [`dispatch_package_reactors_into_scheduler_in`] for a Rust package whose
/// library is loaded (CLOACINA-T-1378): a polling accumulator of a reactor
/// runs its poll function in `library`. With `None` a polling accumulator
/// asks the registered resolver (the Python extension).
pub async fn dispatch_package_reactors_from_library(
    reactor_metadata: &[cloacina_workflow_plugin::ReactorPackageMetadata],
    scheduler: &super::scheduler::ComputationGraphScheduler,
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
                let factory =
                    accumulator_factory_for(&acc.name, acc_type, config, provider_root, library)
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
    /// value; the interval after it polls nothing while that poll still
    /// runs; when it has returned, the next poll gives a value.
    #[tokio::test]
    async fn a_poll_past_its_limit_gives_nothing_and_a_later_poll_gives_a_value() {
        use super::super::accumulator::PollingAccumulator;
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
        use super::super::accumulator::PollingAccumulator;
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

    /// CLOACINA-T-1378: the time limit of a poll is the accumulator's
    /// `timeout`, else 60 seconds.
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

    /// CLOACINA-T-1378: a polling accumulator of a reactor or of the graph is
    /// found, with the manifest's accumulator settings applied.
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

    /// CLOACINA-T-1397: a polling accumulator with no package library and
    /// no registered poll function fails where its factory is made, with
    /// its name. Before, it loaded and gave no value.
    #[test]
    fn a_polling_accumulator_with_no_poll_function_has_no_factory() {
        let error = accumulator_factory_for(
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

    /// CLOACINA-T-1397: the declaration of a graph with such an accumulator
    /// is refused, with the graph, the package and the accumulator.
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

    /// CLOACINA-T-1397: a reactor of a package with such an accumulator is
    /// not loaded. The error names the package, the reactor and the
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
        let scheduler = super::super::scheduler::ComputationGraphScheduler::new(
            super::super::registry::EndpointRegistry::new(),
        );
        let error = dispatch_package_reactors_into_scheduler(
            std::slice::from_ref(&reactor),
            &scheduler,
            &[setting],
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
        assert!(matches!(
            decl_any.reactor.criteria,
            ReactionCriteria::WhenAny
        ));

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
        assert!(matches!(
            decl_all.reactor.criteria,
            ReactionCriteria::WhenAll
        ));
        assert!(matches!(
            decl_all.reactor.strategy,
            InputStrategy::Sequential
        ));
    }
}

/// CLOACINA-T-1381: the host refuses a stream source with `commit = "auto"`
/// where an event is stored only at a later checkpoint (a graph runner), when
/// the reactor loads. The provider is not opened: the refusal is the host's.
#[cfg(test)]
mod commit_mode_tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use cloacina_computation_graph::{CompiledGraphFn, GraphResult, InputCache};

    use super::ProviderStreamAccumulatorFactory;
    use crate::computation_graph::reactor::{InputStrategy, ReactionCriteria};
    use crate::computation_graph::registry::EndpointRegistry;
    use crate::computation_graph::scheduler::{
        AccumulatorDeclaration, AccumulatorFactory, ComputationGraphDeclaration,
        ComputationGraphScheduler, ReactorDeclaration,
    };
    use crate::computation_graph::state_store::MemoryStateStore;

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
                criteria: ReactionCriteria::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: None,
            reactor_name: None,
            topology: None,
        }
    }

    /// A scheduler as the worker of a graph runner makes it.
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
    /// mode: `auto` is the choice of the package.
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
