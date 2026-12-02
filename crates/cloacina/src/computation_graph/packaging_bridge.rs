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
    handle: std::sync::Mutex<fidius_host::PluginHandle>,
    // Keep the temp dir alive so the dylib file isn't deleted while loaded
    _temp_dir: tempfile::TempDir,
}

// Safety: fidius PluginHandle wraps a libloading::Library which is Send.
// We serialize access via Mutex so concurrent calls are safe.
unsafe impl Send for LoadedGraphPlugin {}
unsafe impl Sync for LoadedGraphPlugin {}

impl LoadedGraphPlugin {
    /// Load a graph plugin from library bytes. The library is written to a temp
    /// file, loaded via fidius, and kept resident for reuse. Public so the
    /// execution agent can run whole-graph firings (CLOACI-T-0722).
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
            handle: std::sync::Mutex::new(handle),
            _temp_dir: temp_dir,
        })
    }

    /// Call execute_graph on the loaded plugin.
    pub fn execute_graph(
        &self,
        request: GraphExecutionRequest,
    ) -> Result<cloacina_workflow_plugin::GraphExecutionResult, String> {
        let handle = self
            .handle
            .lock()
            .map_err(|e| format!("Plugin mutex poisoned: {}", e))?;
        handle
            .call_method(METHOD_EXECUTE_GRAPH, &(request,))
            .map_err(|e| format!("execute_graph FFI call failed: {}", e))
    }
}

/// Method index constants for the version-2 `CloacinaPlugin` trait. The
/// canonical definitions live alongside the trait in
/// `cloacina-workflow-plugin`; we re-export them here so existing
/// `crate::computation_graph::packaging_bridge::METHOD_*` consumers don't
/// have to change their import paths.
pub use cloacina_workflow_plugin::{
    METHOD_EXECUTE_GRAPH, METHOD_EXECUTE_TASK, METHOD_GET_CONSTRUCTOR_METADATA,
    METHOD_GET_GRAPH_METADATA, METHOD_GET_REACTOR_METADATA, METHOD_GET_TASK_METADATA,
    METHOD_GET_TRIGGER_METADATA, METHOD_GET_TRIGGERLESS_GRAPH_METADATA, METHOD_INVOKE_TRIGGER_POLL,
    METHOD_INVOKE_TRIGGERLESS_GRAPH,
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
pub fn build_declaration_from_ffi(
    graph_meta: &GraphPackageMetadata,
    library_data: Vec<u8>,
) -> ComputationGraphDeclaration {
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
) -> ComputationGraphDeclaration {
    // Load the library once and keep the handle for reuse.
    // If loading fails (e.g., in tests with fake data), the graph function
    // returns an error on every call instead of panicking at construction.
    let graph_fn: CompiledGraphFn = match LoadedGraphPlugin::load(&library_data) {
        Ok(plugin) => {
            let plugin = Arc::new(plugin);
            Arc::new(move |cache: InputCache| {
                let plugin = plugin.clone();
                Box::pin(async move { execute_graph_via_ffi(&plugin, &cache).await })
            })
        }
        Err(e) => {
            let error_msg = format!("Graph plugin library failed to load: {}", e);
            tracing::warn!("{}", error_msg);
            Arc::new(move |_cache: InputCache| {
                let msg = error_msg.clone();
                Box::pin(async move { GraphResult::error(GraphError::Execution(msg)) })
            })
        }
    };

    declaration_with_graph_fn(graph_meta, graph_fn, provider_root)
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
    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let plugin = plugin.clone();
        Box::pin(async move { execute_graph_via_ffi(&plugin, &cache).await })
    });
    Ok(declaration_with_graph_fn(
        graph_meta,
        graph_fn,
        provider_root,
    ))
}

/// A `ComputationGraphDeclaration` from a package's metadata document, with no
/// code behind its graph (CLOACINA-T-1075). Nothing is opened: the graph
/// function fails each firing it is asked to run with `reason`. A server that
/// loads packages from metadata only uses this; its graph executor sends each
/// firing to an agent of the tenant, which runs the graph.
pub fn build_declaration_without_code(
    graph_meta: &GraphPackageMetadata,
    provider_root: Option<&std::path::Path>,
    reason: String,
) -> ComputationGraphDeclaration {
    let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
        let msg = reason.clone();
        Box::pin(async move { GraphResult::error(GraphError::Execution(msg)) })
    });
    declaration_with_graph_fn(graph_meta, graph_fn, provider_root)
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

fn declaration_with_graph_fn(
    graph_meta: &GraphPackageMetadata,
    graph_fn: CompiledGraphFn,
    provider_root: Option<&std::path::Path>,
) -> ComputationGraphDeclaration {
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
                &acc_entry.accumulator_type,
                &acc_entry.config,
                provider_root,
            );
            AccumulatorDeclaration {
                name: acc_entry.name.clone(),
                factory,
            }
        })
        .collect();

    ComputationGraphDeclaration {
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
    }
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
        );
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
        );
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
        );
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
        );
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
            // The packaged path has no external reactor-driven flusher, so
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
/// (each wraps the registered Python poll fn); there is NO FFI accumulator-invoke
/// method, and none is needed — the poll fn lives in-process. (CLOACI-T-0896)
pub type PollClosure = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;

/// Resolves the poll closure for a polling accumulator by name (returns `None`
/// when the name isn't registered). Installed once by the Python extension.
type PollingClosureBuilder = Box<dyn Fn(&str) -> Option<PollClosure> + Send + Sync>;

static POLLING_CLOSURE_BUILDER: std::sync::OnceLock<PollingClosureBuilder> =
    std::sync::OnceLock::new();

/// Register the polling-accumulator poll-closure resolver for the packaged path
/// (CLOACI-T-0896). Idempotent — the first registration wins. The Python
/// extension calls this at module install so a packaged polling accumulator
/// drives its Python poll fn on the configured interval. A pure-Rust host that
/// never installs one gets a loud passthrough fallback for polling accumulators.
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
}

#[async_trait::async_trait]
impl super::accumulator::PollingAccumulator for ClosurePollingAccumulator {
    type Output = Vec<u8>;

    async fn poll(&mut self) -> Option<Vec<u8>> {
        let f = self.poll_fn.clone();
        tokio::task::spawn_blocking(move || f())
            .await
            .ok()
            .flatten()
    }

    fn interval(&self) -> std::time::Duration {
        self.interval
    }
}

/// Packaged polling-accumulator factory (CLOACI-T-0896). Resolves the poll
/// closure by name at spawn time via the registered builder, then runs
/// `polling_accumulator_runtime` on the configured interval. If no closure is
/// registered for the name, the accumulator simply never emits (logged) rather
/// than failing the load.
pub struct PollingAccumulatorFactory {
    interval: std::time::Duration,
}

impl PollingAccumulatorFactory {
    pub fn new(interval: std::time::Duration) -> Self {
        Self { interval }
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

        let poll_fn = POLLING_CLOSURE_BUILDER
            .get()
            .and_then(|builder| builder(&name));
        if poll_fn.is_none() {
            tracing::warn!(
                accumulator = %name,
                "no poll closure registered for polling accumulator — it will \
                 never emit (CLOACI-T-0896)"
            );
        }
        // No registered closure → a no-op poller that always returns None.
        let poll_fn: PollClosure = poll_fn.unwrap_or_else(|| Arc::new(|| None));

        let checkpoint = config.dal.map(|dal| {
            super::accumulator::CheckpointHandle::new(dal, config.graph_name.clone(), name.clone())
        });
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
        let poller = ClosurePollingAccumulator {
            poll_fn,
            interval: self.interval,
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

/// Where the polls of a Python package's polling accumulators go, on a
/// server that loads packages from their metadata (CLOACINA-T-1156). The
/// server holds the timer, the boundary send and the checkpoint; each poll
/// goes to an agent of the tenant through the dispatcher of the runner.
#[derive(Clone)]
pub struct DispatchedPolls {
    pub tenant_id: String,
    pub package_name: String,
    pub package_version: String,
    pub dispatcher: crate::trigger::PollDispatcherSlot,
}

impl DispatchedPolls {
    fn request(&self, accumulator_name: &str) -> crate::trigger::AccumulatorPollRequest {
        crate::trigger::AccumulatorPollRequest {
            tenant_id: self.tenant_id.clone(),
            package_name: self.package_name.clone(),
            package_version: self.package_version.clone(),
            accumulator_name: accumulator_name.to_string(),
        }
    }
}

/// A polling accumulator with no code here (CLOACINA-T-1156): each poll asks
/// the dispatcher, which runs the poll function on an agent. A poll with no
/// answer emits nothing, as a poll that returned `None`.
struct DispatchedPollingAccumulator {
    request: crate::trigger::AccumulatorPollRequest,
    dispatcher: crate::trigger::PollDispatcherSlot,
    interval: std::time::Duration,
}

fn record_accumulator_poll(outcome: &'static str) {
    metrics::counter!("cloacina_accumulator_polls_total", "outcome" => outcome).increment(1);
}

/// The intervals that passed while one poll ran, past the one it was for.
/// They are skipped, never queued.
fn skipped_intervals(took: std::time::Duration, interval: std::time::Duration) -> u64 {
    if interval.is_zero() {
        return 0;
    }
    (took.as_millis() / interval.as_millis().max(1)) as u64
}

#[async_trait::async_trait]
impl super::accumulator::PollingAccumulator for DispatchedPollingAccumulator {
    /// The JSON bytes of the value, as an in-process poll gives them: the
    /// boundary and the checkpoint have the same shape either way.
    type Output = Vec<u8>;

    async fn poll(&mut self) -> Option<Vec<u8>> {
        let dispatcher = self
            .dispatcher
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(dispatcher) = dispatcher else {
            record_accumulator_poll("missed");
            tracing::warn!(
                accumulator = %self.request.accumulator_name,
                package = %self.request.package_name,
                "polling accumulator not polled: it runs only on the tenant's agents, and this \
                 server has no agent fleet to send the poll to (--default-executor fleet)"
            );
            return None;
        };
        let started = std::time::Instant::now();
        let answer = tokio::time::timeout(
            dispatcher.wait(),
            dispatcher.poll_accumulator(&self.request),
        )
        .await;
        let skipped = skipped_intervals(started.elapsed(), self.interval);
        if skipped > 0 {
            metrics::counter!("cloacina_accumulator_polls_total", "outcome" => "in_flight")
                .increment(skipped);
            tracing::debug!(
                accumulator = %self.request.accumulator_name,
                skipped,
                "polling accumulator: intervals skipped while a poll ran"
            );
        }
        match answer {
            Ok(Ok(Some(value))) => match serde_json::to_vec(&value) {
                Ok(bytes) => {
                    record_accumulator_poll("emit");
                    Some(bytes)
                }
                Err(e) => {
                    record_accumulator_poll("missed");
                    tracing::warn!(
                        accumulator = %self.request.accumulator_name,
                        "polling accumulator: the agent's value could not be encoded: {e}"
                    );
                    None
                }
            },
            Ok(Ok(None)) => {
                record_accumulator_poll("skip");
                None
            }
            Ok(Err(reason)) => {
                record_accumulator_poll("missed");
                tracing::warn!(
                    accumulator = %self.request.accumulator_name,
                    package = %self.request.package_name,
                    "polling accumulator: no value this interval: {reason}"
                );
                None
            }
            Err(_elapsed) => {
                record_accumulator_poll("missed");
                tracing::warn!(
                    accumulator = %self.request.accumulator_name,
                    package = %self.request.package_name,
                    wait_s = dispatcher.wait().as_secs(),
                    "polling accumulator: no answer in time; no value this interval"
                );
                None
            }
        }
    }

    fn interval(&self) -> std::time::Duration {
        self.interval
    }
}

/// The factory of a [`DispatchedPollingAccumulator`] (CLOACINA-T-1156).
struct DispatchedPollingAccumulatorFactory {
    interval: std::time::Duration,
    polls: DispatchedPolls,
}

impl AccumulatorFactory for DispatchedPollingAccumulatorFactory {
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
        );
        let ctx = AccumulatorContext {
            output: sender,
            name: name.clone(),
            shutdown: shutdown_rx,
            checkpoint,
            health: config.health_tx,
        };
        let poller = DispatchedPollingAccumulator {
            request: self.polls.request(&name),
            dispatcher: self.polls.dispatcher.clone(),
            interval: self.interval,
        };
        tracing::info!(
            accumulator = %name,
            package = %self.polls.package_name,
            interval = ?self.interval,
            "polling accumulator polls on the tenant's agents"
        );
        let handle = tokio::spawn(super::accumulator::polling_accumulator_runtime(
            poller, ctx, socket_rx,
        ));
        (socket_tx, handle)
    }
}

/// The factory of an accumulator of type `acc_type`. With `polls`, a polling
/// accumulator polls through the dispatcher (CLOACINA-T-1156); every other
/// type is the same as [`accumulator_factory_for`].
fn accumulator_factory_with_polls(
    acc_type: &str,
    config: &std::collections::HashMap<String, String>,
    provider_root: Option<&std::path::Path>,
    polls: Option<&DispatchedPolls>,
) -> Arc<dyn AccumulatorFactory> {
    match (acc_type, polls) {
        ("polling", Some(polls)) => Arc::new(DispatchedPollingAccumulatorFactory {
            interval: polling_interval_from_config(config),
            polls: polls.clone(),
        }),
        _ => accumulator_factory_for(acc_type, config, provider_root),
    }
}

/// Put a [`DispatchedPollingAccumulator`] in place of each polling
/// accumulator of `accumulators` (CLOACINA-T-1156). `entries` are the
/// declarations the factories were built from, with the manifest applied.
pub fn dispatch_polling_accumulators(
    accumulators: &mut [AccumulatorDeclaration],
    entries: &[cloacina_workflow_plugin::AccumulatorDeclarationEntry],
    polls: &DispatchedPolls,
) {
    for acc in accumulators.iter_mut() {
        if let Some(entry) = entries
            .iter()
            .find(|e| e.name == acc.name && e.accumulator_type == "polling")
        {
            acc.factory =
                accumulator_factory_with_polls("polling", &entry.config, None, Some(polls));
        }
    }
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
fn accumulator_factory_for(
    acc_type: &str,
    config: &std::collections::HashMap<String, String>,
    provider_root: Option<&std::path::Path>,
) -> Arc<dyn AccumulatorFactory> {
    match acc_type {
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
        "polling" => Arc::new(PollingAccumulatorFactory::new(
            polling_interval_from_config(config),
        )),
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
    }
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
                let factory = accumulator_factory_for(&acc_type, &acc_config, provider_root);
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
    dispatch_package_reactors_into_scheduler_with_polls(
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

/// [`dispatch_package_reactors_into_scheduler_in`] where, with `polls`, each
/// polling accumulator polls through the dispatcher (CLOACINA-T-1156).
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

pub async fn dispatch_package_reactors_into_scheduler_with_polls(
    reactor_metadata: &[cloacina_workflow_plugin::ReactorPackageMetadata],
    scheduler: &super::scheduler::ComputationGraphScheduler,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
    tenant_id: Option<String>,
    provider_root: Option<&std::path::Path>,
    graph_reactor: Option<(&str, InputStrategy)>,
    polls: Option<&DispatchedPolls>,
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
                let factory = match accumulator_overrides
                    .iter()
                    .find(|cfg| cfg.name == acc.name)
                {
                    Some(override_cfg) => accumulator_factory_with_polls(
                        &override_cfg.accumulator_type,
                        &override_cfg.config,
                        provider_root,
                        polls,
                    ),
                    None => accumulator_factory_with_polls(
                        &acc.accumulator_type,
                        &acc.config,
                        provider_root,
                        polls,
                    ),
                };
                AccumulatorDeclaration {
                    name: acc.name.clone(),
                    factory,
                }
            })
            .collect();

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

        let decl = build_declaration_from_ffi(&meta, vec![0u8; 100]);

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
        let decl_any = build_declaration_from_ffi(&meta_any, vec![]);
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
        let decl_all = build_declaration_from_ffi(&meta_all, vec![]);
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
