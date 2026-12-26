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

//! Package loader: it reads the metadata of workflow library files.
//!
//! This module loads dynamic library files (.so/.dylib/.dll) through the
//! fidius-host plugin API, and reads the package metadata from them.

use serde::{Deserialize, Serialize};
use std::path::Path;
use tempfile::TempDir;
use tokio::fs;

use crate::registry::error::LoaderError;

/// Get the dynamic library extension of this platform.
pub fn get_library_extension() -> &'static str {
    if cfg!(target_os = "windows") {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    }
}

/// The source of a package library (CLOACINA-T-1505). `Bytes`: the
/// reconciler reads the library from the database. `File`: an agent keeps
/// the library in its cache. Each load writes the library to a temp path of
/// its own, so that `dlopen` opens an image of its own. The file system
/// copies a file: this process does not read its bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum LibrarySource<'a> {
    /// The library's bytes.
    Bytes(&'a [u8]),
    /// The path of the library file.
    File(&'a Path),
}

impl LibrarySource<'_> {
    /// Write the library at `dest`.
    pub(crate) fn stage(self, dest: &Path) -> std::io::Result<()> {
        match self {
            Self::Bytes(bytes) => std::fs::write(dest, bytes),
            Self::File(path) => std::fs::copy(path, dest).map(|_| ()),
        }
    }

    /// Write the library at `dest`, off the async runtime's threads.
    pub(crate) async fn stage_async(self, dest: &Path) -> Result<(), LoaderError> {
        let written = match self {
            Self::Bytes(bytes) => fs::write(dest, bytes).await,
            Self::File(path) => fs::copy(path, dest).await.map(|_| ()),
        };
        written.map_err(|e| LoaderError::FileSystem {
            path: dest.to_string_lossy().to_string(),
            error: e.to_string(),
        })
    }
}

/// The plugin error code of `get_graph_metadata` for a package with no graph.
const NO_GRAPH_CODE: &str = "NOT_SUPPORTED";

/// The answer of the `get_graph_metadata` call of a library (CLOACINA-T-1153).
///
/// `None` when the package has no graph: the library does not implement the
/// call, or it answers `NOT_SUPPORTED`. Any other failure gives an error that
/// names it. An example is a package that declares two graphs. Then the load
/// fails, and the package does not load without its graph.
pub(crate) fn graph_metadata_of(
    answer: Result<cloacina_workflow_plugin::GraphPackageMetadata, fidius_host::CallError>,
) -> Result<Option<cloacina_workflow_plugin::GraphPackageMetadata>, LoaderError> {
    match answer {
        Ok(meta) => Ok(Some(meta)),
        Err(fidius_host::CallError::NotImplemented { .. }) => Ok(None),
        Err(fidius_host::CallError::Plugin(e)) if e.code == NO_GRAPH_CODE => Ok(None),
        Err(fidius_host::CallError::Plugin(e)) => Err(LoaderError::MetadataExtraction {
            reason: format!(
                "the library cannot give its computation graph: {} ({})",
                e.message, e.code
            ),
        }),
        Err(e) => Err(LoaderError::MetadataExtraction {
            reason: format!("the library cannot give its computation graph: {e}"),
        }),
    }
}

/// Refuse a workflow library whose descriptor names another plugin interface
/// version than this build loads (CLOACINA-T-1085). At load, fidius checks its
/// own ABI, not the interface. So the workflow loaders call this function
/// before the first method call. The error names both versions
/// ([`crate::registry::plugin_interface::interface_mismatch`]).
pub(crate) fn check_loaded_interface(
    plugin: &fidius_host::loader::LoadedPlugin,
    library_path: &Path,
) -> Result<(), LoaderError> {
    check_loaded_interface_against(plugin, library_path, crate::fleet::PLUGIN_INTERFACE_VERSION)
}

/// [`check_loaded_interface`] against the interface version `loads`.
fn check_loaded_interface_against(
    plugin: &fidius_host::loader::LoadedPlugin,
    library_path: &Path,
    loads: u32,
) -> Result<(), LoaderError> {
    crate::registry::plugin_interface::check_plugin_interface_against(
        plugin.info.interface_version,
        loads,
    )
    .map_err(|error| LoaderError::LibraryLoad {
        path: library_path.to_string_lossy().to_string(),
        error,
    })
}

/// The metadata of a workflow package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageMetadata {
    /// Package name.
    pub package_name: String,
    /// The workflow name that the package registers (the
    /// `#[workflow(name = "...")]` value). The runner and the cron scheduler
    /// run the workflow by this name. It is not the same as `package_name`
    /// (for example, package `demo-slow-rust` has workflow `demo_slow_workflow`).
    /// The registry stores it, so the API can show it and callers can run the
    /// workflow by it (CLOACINA-T-0671, CLOACINA-T-0663). `#[serde(default)]` lets older
    /// stored metadata without this field deserialize.
    #[serde(default)]
    pub workflow_name: String,
    /// Package version. The library gives no version, so [`PackageLoader`]
    /// sets "1.0.0".
    pub version: String,
    /// Package description.
    pub description: Option<String>,
    /// Package author.
    pub author: Option<String>,
    /// The tasks of this package.
    pub tasks: Vec<TaskMetadata>,
    /// Workflow graph data, if the package has it.
    pub graph_data: Option<serde_json::Value>,
    /// The CPU architecture. [`PackageLoader`] gives the architecture of the
    /// host that reads the library; it does not read it from the library.
    pub architecture: String,
    /// The required symbols of the library. [`PackageLoader`] always gives
    /// `fidius_get_registry`.
    pub symbols: Vec<String>,
    /// COLLIERY-I-0101, T-A: the names of the triggers that the workflow of this package
    /// subscribes to, from `#[workflow(triggers = […])]`. The reconciler binds
    /// each named trigger to the workflow at load time.
    #[serde(default)]
    pub workflow_triggers: Vec<String>,
    /// CLOACINA-T-1224: the reactors the workflow subscribes to, from
    /// `#[workflow(triggers = [reactor("name", when = "...")])]`. The
    /// reconciler writes their subscription rows at load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflow_reactor_subscriptions: Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>,
    /// COLLIERY-I-0127, CLOACINA-T-0756: the declared workflow params from
    /// `#[workflow(params(...))]`. Each is a named input slot with a JSON Schema
    /// type. The loader reads them through the input-interface FFI entry point.
    /// Empty for packages that declare none or that are older than the entry
    /// point.
    #[serde(default)]
    pub declared_params: Vec<cloacina_api_types::InputSlot>,
    /// COLLIERY-I-0127, CLOACINA-T-0758: the declared input interfaces of the other
    /// injectable surfaces of the package (computation graphs, reactors,
    /// accumulators). The loader reads them from the same `get_input_interface`
    /// entry point. With them, the server checks an injection of an operator
    /// (reactor fire, accumulator inject) against the boundary types of the
    /// surface. Empty when the package declares none or is older than the
    /// entry point.
    #[serde(default)]
    pub declared_surfaces: Vec<cloacina_api_types::DeclaredSurface>,
    /// CLOACINA-T-0754: the raw doc parse of the compiler at build time (`what`
    /// and `why` for each local task id). The registry keeps it verbatim. A load
    /// path that makes the task list AFTER the build can then merge the docs
    /// again. The Python path is such a path: it has no cdylib, so the
    /// reconciler writes its `tasks` at load. A Rust package gets its docs in
    /// `tasks` at build; this map is the lasting source in both cases.
    ///
    /// Empty for a package with no docs, and for metadata older than the field.
    #[serde(default)]
    pub task_docs: std::collections::HashMap<String, TaskDocs>,
    /// CLOACINA-T-1048: the platforms that a Python package can run on, from
    /// `[metadata.vendored]` of its manifest at upload. A platform is
    /// `<arch>-<os>`, in the form that an agent reports for itself. `None`
    /// means any platform. That is a Rust package, a Python package with no
    /// vendored dependencies, or one whose vendored dependencies are pure
    /// Python. Fleet dispatch reads it through `DispatchPackage::python_platforms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python_platforms: Option<Vec<String>>,
    /// CLOACINA-T-1372: the origin of the package, from `[metadata] source` of
    /// its manifest at upload. The build keeps it, because the merge of a build
    /// replaces only the fields that the code gives. `None`: the manifest has no
    /// source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<cloacina_api_types::PackageSource>,
}

/// The `[metadata] source` of a manifest as the API type (CLOACINA-T-1372).
pub(crate) fn api_source(
    source: &cloacina_workflow_plugin::PackageSource,
) -> cloacina_api_types::PackageSource {
    cloacina_api_types::PackageSource {
        repository: source.repository.clone(),
        commit: source.commit.clone(),
        path: source.path.clone(),
        dirty: source.dirty,
    }
}

/// The source in the `metadata` JSON of a row. `None` when the JSON has no
/// source, or the function cannot read it.
pub(crate) fn source_of_metadata_json(json: &str) -> Option<cloacina_api_types::PackageSource> {
    #[derive(Deserialize)]
    struct SourceOnly {
        #[serde(default)]
        source: Option<cloacina_api_types::PackageSource>,
    }
    serde_json::from_str::<SourceOnly>(json).ok()?.source
}

/// The metadata of one task.
#[doc(hidden)] // Not API. Stays `pub`: it is the type of the public field `PackageMetadata::tasks`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskMetadata {
    /// Task index in the package.
    pub index: u32,
    /// Local task ID.
    pub local_id: String,
    /// Namespaced ID template.
    pub namespaced_id_template: String,
    /// Task dependencies as a list of local task IDs.
    pub dependencies: Vec<String>,
    /// Description for a person to read.
    pub description: String,
    /// Source location.
    pub source_location: String,
    /// CLOACINA-T-0752 "what": a short summary of what the task does. The
    /// compiler parses it from the doc comment or docstring of the author at
    /// build time. `None` when the task has no doc. `#[serde(default)]` lets
    /// older stored metadata deserialize.
    #[serde(default)]
    pub doc_what: Option<String>,
    /// CLOACINA-T-0752 "why": the reason for the task (why it exists, when it is
    /// important), from the doc comment or docstring. `None` when there is none.
    #[serde(default)]
    pub doc_why: Option<String>,
}

/// Structured "what and why" docs for one task (CLOACINA-T-0752). The compiler
/// parses them from the source of the author (Rust doc comments, Python
/// docstrings) and writes them over the stored [`TaskMetadata`]. The key is the
/// local id of the task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskDocs {
    /// Short summary of what the task does.
    pub what: Option<String>,
    /// The reason: why the task exists, or when it is important.
    pub why: Option<String>,
}

/// Install the `CloacinaHost` callback table of the engine on a library that
/// just loaded (CLOACINA-T-0897). Then a packaged task that calls `defer_until`
/// can call back for its concurrency slot. The function first calls
/// [`bind_engine_log`].
///
/// A failure does not stop the load, in three ways:
///
/// * A package that declares no host interface imports nothing. Every package
///   from a build before this interface is such a package. `bind` reports
///   `false`, and the package loads and runs as before. So the change does not
///   make every package build again.
/// * A version or hash mismatch is a LOAD-time error from fidius. The function
///   logs it and does not return it. The tasks of the package still run if
///   none of them defers. A task that defers gets a clear `NotBound` at its
///   first `defer_until`; the package still loads.
/// * A library takes one bind only. fidius refuses a second bind, and the
///   function logs it.
pub(crate) fn bind_engine_host(loaded: &fidius_host::loader::LoadedLibrary, library_path: &Path) {
    use cloacina_workflow_plugin::{CloacinaHost, CloacinaHostBinding};

    bind_engine_log(loaded, library_path);

    let host: std::sync::Arc<dyn CloacinaHost> = std::sync::Arc::new(crate::executor::EngineHost);
    match CloacinaHostBinding::bind(loaded, host) {
        Ok(true) => {
            tracing::debug!(
                library = %library_path.display(),
                "CloacinaHost bound — package can use defer_until"
            );
        }
        Ok(false) => {
            // The common case: the package never imports the interface.
            tracing::trace!(
                library = %library_path.display(),
                "package imports no host interface; nothing bound"
            );
        }
        Err(e) => {
            tracing::warn!(
                library = %library_path.display(),
                error = %e,
                "could not bind CloacinaHost — tasks in this package that call \
                 defer_until will fail with a not-bound error; the rest run normally"
            );
        }
    }
}

/// Install the `CloacinaLog` table of the engine on a library that just loaded
/// (CLOACINA-T-1099). Then this process writes the `tracing` and `log` lines
/// of the package to its log, in the span of the task that runs.
///
/// A package from a build before the interface declares no such import. `bind`
/// reports `false`, and the lines of the package go nowhere, as before. The
/// function logs a mismatch or a second bind; the package still runs.
// Cognitive complexity 31 (limit 25), 3 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) fn bind_engine_log(loaded: &fidius_host::loader::LoadedLibrary, library_path: &Path) {
    use cloacina_workflow_plugin::{CloacinaLog, CloacinaLogBinding};

    let host: std::sync::Arc<dyn CloacinaLog> = std::sync::Arc::new(crate::task_logs::EngineLog);
    match CloacinaLogBinding::bind(loaded, host) {
        Ok(true) => {
            tracing::debug!(
                library = %library_path.display(),
                "CloacinaLog bound: the package's log lines go to this process's log"
            );
        }
        Ok(false) => {
            tracing::debug!(
                library = %library_path.display(),
                "package imports no CloacinaLog (built before it existed): its tracing and \
                 log lines are not written"
            );
        }
        // The library was opened and bound before in this process (a native
        // provider is opened once per member, CLOACINA-T-1150): the first bind
        // stays in effect.
        Err(fidius_host::LoadError::HostBindFailed { code, .. })
            if code == fidius_core::host_ffi::BIND_ERR_ALREADY_BOUND =>
        {
            tracing::debug!(
                library = %library_path.display(),
                "CloacinaLog already bound for this library"
            );
        }
        Err(e) => {
            tracing::warn!(
                library = %library_path.display(),
                error = %e,
                "could not bind CloacinaLog: the package's tracing and log lines are not \
                 written; its tasks run normally"
            );
        }
    }
}

/// Shared cache of plugin handles. The handles stay open, so no library gets a
/// `dlclose`.
///
/// fidius uses the `inventory` crate. It builds a global intrusive linked list
/// through `__attribute__((constructor))`. A `dlclose` of a cdylib unmaps the
/// list nodes, but the head pointer still points to them. A second cdylib then
/// crashes when its constructors walk the bad list (macOS sends SIGKILL). With
/// the handles open, no `dlclose` occurs.
pub(crate) type PluginHandleCache =
    std::sync::Arc<std::sync::Mutex<Vec<fidius_host::PluginHandle>>>;

/// Reads the metadata of compiled workflow libraries through fidius. It
/// writes each library to a file in its own temporary directory, and then
/// opens that file.
pub struct PackageLoader {
    temp_dir: TempDir,
    /// Shared cache of plugin handles. It stops a `dlclose` of a loaded library.
    handle_cache: PluginHandleCache,
    /// The plugin interface version that this loader opens (CLOACINA-T-1209).
    plugin_interface: u32,
}

impl PackageLoader {
    /// Create a package loader with its own temporary directory and handle cache.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::TempDirectory` when the function cannot make the
    /// temporary directory.
    pub fn new() -> Result<Self, LoaderError> {
        Self::with_handle_cache(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())))
    }

    /// Create a package loader with a shared handle cache.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::TempDirectory` when the function cannot make the
    /// temporary directory.
    pub fn with_handle_cache(cache: PluginHandleCache) -> Result<Self, LoaderError> {
        let temp_dir = TempDir::new().map_err(|e| LoaderError::TempDirectory {
            error: e.to_string(),
        })?;

        Ok(Self {
            temp_dir,
            handle_cache: cache,
            plugin_interface: crate::fleet::PLUGIN_INTERFACE_VERSION,
        })
    }

    /// The first plugin of an open library. The function refuses it when its
    /// interface version is not the one that this loader opens
    /// (CLOACINA-T-1085, CLOACINA-T-1209). So no call goes into a library of
    /// another interface.
    fn checked_plugin(
        &self,
        loaded: fidius_host::loader::LoadedLibrary,
        library_path: &Path,
    ) -> Result<fidius_host::loader::LoadedPlugin, LoaderError> {
        let plugin =
            loaded
                .plugins
                .into_iter()
                .next()
                .ok_or_else(|| LoaderError::MetadataExtraction {
                    reason: "Plugin library contains no plugins".to_string(),
                })?;
        check_loaded_interface_against(&plugin, library_path, self.plugin_interface)?;
        Ok(plugin)
    }

    /// Get the shared handle cache (to give to a `TaskRegistrar`).
    pub fn handle_cache(&self) -> PluginHandleCache {
        self.handle_cache.clone()
    }

    /// Make graph data from the task dependencies.
    fn generate_graph_data_from_tasks(
        &self,
        tasks: &[TaskMetadata],
    ) -> Result<serde_json::Value, LoaderError> {
        let mut nodes = Vec::new();
        let mut edges = Vec::new();

        for task in tasks {
            nodes.push(serde_json::json!({
                "id": task.local_id,
                "label": task.local_id,
                "description": task.description,
                "node_type": "task"
            }));
        }

        for task in tasks {
            for dependency in &task.dependencies {
                edges.push(serde_json::json!({
                    "source": dependency,
                    "target": task.local_id,
                    "edge_type": "dependency"
                }));
            }
        }

        Ok(serde_json::json!({
            "nodes": nodes,
            "edges": edges,
            "metadata": {
                "task_count": tasks.len(),
                "generated_from": "task_dependencies"
            }
        }))
    }

    /// Read the metadata from the bytes of a compiled library.
    ///
    /// # Arguments
    ///
    /// * `package_data` - Raw bytes of the compiled cdylib (.so / .dylib).
    ///   The reconciler unpacks and compiles a source archive before it calls
    ///   this method.
    ///
    /// # Returns
    ///
    /// * `Ok(PackageMetadata)` - The metadata of the package
    /// * `Err(LoaderError)` - If the read fails
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::FileSystem` when the bytes do not write to a temporary
    /// file. Returns `LoaderError::LibraryLoad` when the library does not load.
    /// Returns `LoaderError::MetadataExtraction` when the library has no plugin, or
    /// the `get_task_metadata` call fails. The function also fails when the plugin
    /// interface version does not match.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn extract_metadata(
        &self,
        package_data: &[u8],
    ) -> Result<PackageMetadata, LoaderError> {
        let library_extension = get_library_extension();
        let unique_id = uuid::Uuid::new_v4();
        let temp_path = self
            .temp_dir
            .path()
            .join(format!("pkg_{}.{}", unique_id, library_extension));
        fs::write(&temp_path, package_data)
            .await
            .map_err(|e| LoaderError::FileSystem {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            })?;

        self.extract_metadata_from_so(&temp_path).await
    }

    /// Read the metadata from a library file through the fidius-host plugin API.
    ///
    /// The function keeps the plugin handle in the cache, so the library gets no
    /// `dlclose` ([`PluginHandleCache`] gives the reason).
    async fn extract_metadata_from_so(
        &self,
        library_path: &Path,
    ) -> Result<PackageMetadata, LoaderError> {
        // Load via fidius-host — validates magic, ABI version, wire format, etc.
        let loaded = crate::registry::loader::load_native_library(library_path).map_err(
            |e: crate::registry::loader::NativeLoadError| LoaderError::LibraryLoad {
                path: library_path.to_string_lossy().to_string(),
                error: e.to_string(),
            },
        )?;

        // CLOACINA-T-0897: install the host-callback table BEFORE any plugin
        // method runs, so a task that calls `defer_until` can reach back for
        // its slot. Must happen here — `loaded` is consumed just below, and
        // binding is per loaded library.
        bind_engine_host(&loaded, library_path);

        let plugin = self.checked_plugin(loaded, library_path)?;

        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        let ffi_metadata: cloacina_workflow_plugin::PackageTasksMetadata = handle
            .call_method(cloacina_workflow_plugin::METHOD_GET_TASK_METADATA, &())
            .map_err(|e| LoaderError::MetadataExtraction {
                reason: format!("Failed to call get_task_metadata: {}", e),
            })?;

        // COLLIERY-I-0127 / CLOACINA-T-0756: pull the declared input interface (method index
        // 9, optional since v3). Older packages return NotImplemented → no
        // declared params. The workflow-surface entry's `slots_json` is a JSON
        // array of InputSlot.
        let iface_result: Result<
            cloacina_workflow_plugin::InputInterfaceDescriptor,
            fidius_host::CallError,
        > = handle.call_method(cloacina_workflow_plugin::METHOD_GET_INPUT_INTERFACE, &());
        let (declared_params, declared_surfaces): (
            Vec<cloacina_api_types::InputSlot>,
            Vec<cloacina_api_types::DeclaredSurface>,
        ) = match iface_result {
            Ok(desc) => {
                let mut params: Vec<cloacina_api_types::InputSlot> = Vec::new();
                let mut surfaces: Vec<cloacina_api_types::DeclaredSurface> = Vec::new();
                for e in desc.entries {
                    let slots =
                        serde_json::from_str::<Vec<cloacina_api_types::InputSlot>>(&e.slots_json)
                            .unwrap_or_default();
                    if e.surface_kind == "workflow" {
                        // Workflow params land in declared_params (CLOACINA-T-0756).
                        params.extend(slots);
                    } else {
                        // graph / reactor / accumulator surfaces (CLOACINA-T-0758).
                        surfaces.push(cloacina_api_types::DeclaredSurface {
                            kind: e.surface_kind,
                            name: e.surface_name,
                            slots,
                        });
                    }
                }
                (params, surfaces)
            }
            Err(fidius_host::CallError::NotImplemented { .. }) => (Vec::new(), Vec::new()),
            Err(e) => {
                tracing::warn!(
                    "get_input_interface failed: {:?}; treating as no declared interface",
                    e
                );
                (Vec::new(), Vec::new())
            }
        };

        // Keep the handle alive — dropping it triggers dlclose which corrupts
        // the inventory linked list (see struct-level docs).
        // PluginHandle holds an Arc<Library> that keeps the dylib mapped.
        if let Ok(mut cache) = self.handle_cache.lock() {
            cache.push(handle);
        }

        let mut pkg = self.convert_plugin_metadata_to_rust(ffi_metadata)?;
        pkg.declared_params = declared_params;
        pkg.declared_surfaces = declared_surfaces;
        Ok(pkg)
    }

    /// Convert the `PackageTasksMetadata` of the fidius plugin into the
    /// `PackageMetadata` struct that the rest of the registry uses.
    fn convert_plugin_metadata_to_rust(
        &self,
        meta: cloacina_workflow_plugin::PackageTasksMetadata,
    ) -> Result<PackageMetadata, LoaderError> {
        let tasks: Vec<TaskMetadata> = meta
            .tasks
            .into_iter()
            .map(|t| TaskMetadata {
                index: t.index,
                local_id: t.id,
                namespaced_id_template: t.namespaced_id_template,
                dependencies: t.dependencies,
                description: t.description,
                source_location: t.source_location,
                // FFI metadata carries no docs; the compiler overlays parsed
                // doc-comments at build success (CLOACINA-T-0752).
                doc_what: None,
                doc_why: None,
            })
            .collect();

        // Build graph data from tasks if no serialized graph is present
        let graph_data = match meta.graph_data_json.as_deref() {
            Some(json) if !json.trim().is_empty() => {
                match serde_json::from_str::<serde_json::Value>(json) {
                    Ok(v) => Some(v),
                    Err(_) => {
                        tracing::debug!(
                            "graph_data_json is not valid JSON, generating from {} tasks",
                            tasks.len()
                        );
                        self.generate_graph_data_from_tasks(&tasks).ok()
                    }
                }
            }
            _ => {
                if !tasks.is_empty() {
                    self.generate_graph_data_from_tasks(&tasks).ok()
                } else {
                    None
                }
            }
        };

        let architecture = if cfg!(target_arch = "x86_64") {
            "x86_64".to_string()
        } else if cfg!(target_arch = "aarch64") {
            "aarch64".to_string()
        } else {
            std::env::consts::ARCH.to_string()
        };

        Ok(PackageMetadata {
            package_name: meta.package_name,
            workflow_name: meta.workflow_name,
            version: "1.0.0".to_string(),
            description: meta.package_description,
            author: meta.package_author,
            tasks,
            graph_data,
            architecture,
            symbols: vec!["fidius_get_registry".to_string()],
            workflow_triggers: meta.triggers,
            workflow_reactor_subscriptions: meta.reactor_subscriptions,
            // Populated by the caller via the input-interface entrypoint
            // (extract_metadata_from_so); empty here.
            declared_params: Vec::new(),
            declared_surfaces: Vec::new(),
            // Docs come from the compiler parse at build success (CLOACINA-T-0754).
            task_docs: Default::default(),
            python_platforms: None,
            source: None,
        })
    }

    /// Read the computation graph metadata from the bytes of a compiled library.
    ///
    /// The function calls `get_graph_metadata()` (method index 2) on the fidius
    /// plugin. It returns `None` when the package has no graph
    /// (`graph_metadata_of`), for example a package of workflows only.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::FileSystem` when the bytes do not write to a temporary
    /// file. Returns `LoaderError::LibraryLoad` when the library does not load.
    /// Returns `LoaderError::MetadataExtraction` when the library has no plugin, or
    /// the graph call fails for a reason other than "no graph". The function also
    /// fails when the plugin interface version does not match.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn extract_graph_metadata(
        &self,
        package_data: &[u8],
    ) -> Result<Option<cloacina_workflow_plugin::GraphPackageMetadata>, LoaderError> {
        let library_extension = get_library_extension();
        let temp_path = self.temp_dir.path().join(format!(
            "graph_{}.{}",
            uuid::Uuid::new_v4(),
            library_extension
        ));
        fs::write(&temp_path, package_data)
            .await
            .map_err(|e| LoaderError::FileSystem {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            })?;

        let loaded = crate::registry::loader::load_native_library(&temp_path).map_err(
            |e: crate::registry::loader::NativeLoadError| LoaderError::LibraryLoad {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            },
        )?;

        // CLOACINA-T-1209: the graph read checks the interface as the task
        // read does.
        let plugin = self.checked_plugin(loaded, &temp_path)?;

        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        let result = graph_metadata_of(
            handle.call_method::<(), cloacina_workflow_plugin::GraphPackageMetadata>(
                cloacina_workflow_plugin::METHOD_GET_GRAPH_METADATA,
                &(),
            ),
        );

        // Keep handle alive to prevent dlclose
        if let Ok(mut cache) = self.handle_cache.lock() {
            cache.push(handle);
        }

        result
    }

    /// Read the reactor metadata from the bytes of a compiled library (T-B,
    /// COLLIERY-I-0101).
    ///
    /// The function calls `get_reactor_metadata()` (method index 4) on the
    /// fidius plugin. Two kinds of plugin give `Ok(vec![])` here: a plugin
    /// older than trait v2, and a per-macro `_ffi` block that emits the empty
    /// stub. Real reactor entries come from packages that build against the
    /// unified `cloacina::package!()` shell.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::FileSystem` when the bytes do not write to a temporary
    /// file. Returns `LoaderError::LibraryLoad` when the library does not load.
    /// Returns `LoaderError::MetadataExtraction` when the library has no plugin, or
    /// the reactor metadata call fails. The function also fails when the plugin
    /// interface version does not match.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn extract_reactor_metadata(
        &self,
        package_data: &[u8],
    ) -> Result<Vec<cloacina_workflow_plugin::ReactorPackageMetadata>, LoaderError> {
        let library_extension = get_library_extension();
        let temp_path = self.temp_dir.path().join(format!(
            "reactor_{}.{}",
            uuid::Uuid::new_v4(),
            library_extension
        ));
        fs::write(&temp_path, package_data)
            .await
            .map_err(|e| LoaderError::FileSystem {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            })?;

        let loaded = crate::registry::loader::load_native_library(&temp_path).map_err(
            |e: crate::registry::loader::NativeLoadError| LoaderError::LibraryLoad {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            },
        )?;

        let plugin = self.checked_plugin(loaded, &temp_path)?;

        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        let result = crate::computation_graph::packaging_bridge::call_get_reactor_metadata(&handle)
            .map_err(|e| LoaderError::MetadataExtraction { reason: e });

        if let Ok(mut cache) = self.handle_cache.lock() {
            cache.push(handle);
        }

        result
    }

    /// Read the packaged `constructor!(...)` node declarations from the bytes of
    /// a compiled library (CLOACINA-T-0832).
    ///
    /// The function calls `get_constructor_metadata()` (method index 10) on the
    /// fidius plugin. A plugin older than trait v4 gives `Ok(vec![])` here. The
    /// host links the WASM constructor loader. It resolves each
    /// [`cloacina_workflow_plugin::ConstructorPackageMetadata`] with
    /// `load_constructor_node`, which applies the capability grants of the
    /// tenant. Then it puts the node into the rebuilt workflow DAG.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::FileSystem` when the bytes do not write to a temporary
    /// file. Returns `LoaderError::LibraryLoad` when the library does not load.
    /// Returns `LoaderError::MetadataExtraction` when the library has no plugin, or
    /// the constructor metadata call fails. The function also fails when the plugin
    /// interface version does not match.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn extract_constructor_metadata(
        &self,
        package_data: &[u8],
    ) -> Result<Vec<cloacina_workflow_plugin::ConstructorPackageMetadata>, LoaderError> {
        self.constructor_metadata_of(LibrarySource::Bytes(package_data))
            .await
    }

    /// `extract_constructor_metadata` of the library file at
    /// `library`, with no copy of its bytes in memory (CLOACINA-T-1505).
    ///
    /// # Errors
    ///
    /// Returns the errors of `extract_constructor_metadata`. The
    /// `LoaderError::FileSystem` case is a failed copy of `library`.
    pub async fn extract_constructor_metadata_from_file(
        &self,
        library: &Path,
    ) -> Result<Vec<cloacina_workflow_plugin::ConstructorPackageMetadata>, LoaderError> {
        self.constructor_metadata_of(LibrarySource::File(library))
            .await
    }

    async fn constructor_metadata_of(
        &self,
        library: LibrarySource<'_>,
    ) -> Result<Vec<cloacina_workflow_plugin::ConstructorPackageMetadata>, LoaderError> {
        let library_extension = get_library_extension();
        let temp_path = self.temp_dir.path().join(format!(
            "constructor_{}.{}",
            uuid::Uuid::new_v4(),
            library_extension
        ));
        library.stage_async(&temp_path).await?;

        let loaded = crate::registry::loader::load_native_library(&temp_path).map_err(
            |e: crate::registry::loader::NativeLoadError| LoaderError::LibraryLoad {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            },
        )?;

        let plugin = self.checked_plugin(loaded, &temp_path)?;

        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        let result =
            crate::computation_graph::packaging_bridge::call_get_constructor_metadata(&handle)
                .map_err(|e| LoaderError::MetadataExtraction { reason: e });

        if let Ok(mut cache) = self.handle_cache.lock() {
            cache.push(handle);
        }

        result
    }

    /// Read the trigger metadata from the bytes of a compiled library (T-B,
    /// COLLIERY-I-0101).
    ///
    /// The function calls `get_trigger_metadata()` (method index 5) on the
    /// fidius plugin. The reconciler reads the `cron_expression` field of each
    /// entry, and sends a cron trigger and a custom trigger on different paths.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::FileSystem` when the bytes do not write to a temporary
    /// file. Returns `LoaderError::LibraryLoad` when the library does not load.
    /// Returns `LoaderError::MetadataExtraction` when the library has no plugin, or
    /// the trigger metadata call fails. The function also fails when the plugin
    /// interface version does not match.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn extract_trigger_metadata(
        &self,
        package_data: &[u8],
    ) -> Result<Vec<cloacina_workflow_plugin::TriggerPackageMetadata>, LoaderError> {
        let library_extension = get_library_extension();
        let temp_path = self.temp_dir.path().join(format!(
            "trigger_{}.{}",
            uuid::Uuid::new_v4(),
            library_extension
        ));
        fs::write(&temp_path, package_data)
            .await
            .map_err(|e| LoaderError::FileSystem {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            })?;

        let loaded = crate::registry::loader::load_native_library(&temp_path).map_err(
            |e: crate::registry::loader::NativeLoadError| LoaderError::LibraryLoad {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            },
        )?;

        let plugin = self.checked_plugin(loaded, &temp_path)?;

        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        let result = crate::computation_graph::packaging_bridge::call_get_trigger_metadata(&handle)
            .map_err(|e| LoaderError::MetadataExtraction { reason: e });

        if let Ok(mut cache) = self.handle_cache.lock() {
            cache.push(handle);
        }

        result
    }

    /// Read the metadata of the trigger-less computation graphs from the bytes
    /// of a compiled library (after CLOACINA-T-0553: the FFI bridge of trigger-less
    /// graphs).
    ///
    /// The function calls `get_triggerless_graph_metadata()` (method index 7)
    /// on the fidius plugin. It returns one entry for each
    /// `#[computation_graph]` without a `trigger = reactor(...)` clause. The
    /// reconciler puts each into the runtime with a host-side adapter. The
    /// adapter sends `graph_fn` through `invoke_triggerless_graph` (FFI method
    /// index 8). A plugin that does not implement the call gives an empty list.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::FileSystem` when the bytes do not write to a temporary
    /// file. Returns `LoaderError::LibraryLoad` when the library does not load.
    /// Returns `LoaderError::MetadataExtraction` when the library has no plugin, or
    /// the call fails for a reason other than "not implemented". The function also
    /// fails when the plugin interface version does not match.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn extract_triggerless_graph_metadata(
        &self,
        package_data: &[u8],
    ) -> Result<Vec<cloacina_workflow_plugin::TriggerlessGraphMetadataEntry>, LoaderError> {
        let library_extension = get_library_extension();
        let temp_path = self.temp_dir.path().join(format!(
            "triggerless_{}.{}",
            uuid::Uuid::new_v4(),
            library_extension
        ));
        fs::write(&temp_path, package_data)
            .await
            .map_err(|e| LoaderError::FileSystem {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            })?;

        let loaded = crate::registry::loader::load_native_library(&temp_path).map_err(
            |e: crate::registry::loader::NativeLoadError| LoaderError::LibraryLoad {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            },
        )?;

        let plugin = self.checked_plugin(loaded, &temp_path)?;

        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        // Method index 7 = get_triggerless_graph_metadata. NotImplemented
        // (older plugins) returns an Ok(Vec::new()) at the call_method
        // layer — the reconciler treats that as "package declares no
        // trigger-less graphs".
        let result: Result<
            Vec<cloacina_workflow_plugin::TriggerlessGraphMetadataEntry>,
            fidius_host::CallError,
        > = handle.call_method(
            cloacina_workflow_plugin::METHOD_GET_TRIGGERLESS_GRAPH_METADATA,
            &(),
        );

        let out = match result {
            Ok(v) => Ok(v),
            Err(fidius_host::CallError::NotImplemented { .. }) => Ok(Vec::new()),
            Err(e) => Err(LoaderError::MetadataExtraction {
                reason: format!("get_triggerless_graph_metadata failed: {:?}", e),
            }),
        };

        if let Ok(mut cache) = self.handle_cache.lock() {
            cache.push(handle);
        }

        out
    }

    /// Read the full metadata of a library file with one open
    /// (CLOACINA-T-1074).
    ///
    /// The function opens the library at `library_path`. It makes every
    /// metadata call of the load path. These calls read the task metadata, the
    /// input interface, the graph, the reactors, the triggers, the trigger-less
    /// graphs and the constructor nodes. The open runs the load-time code of the
    /// library. So on a server, this function runs only in the describe child of
    /// the compiler.
    ///
    /// A method that the library does not implement gives an empty list, as in
    /// the load path. A graph call that answers "no graph" means no graph, as in
    /// `extract_graph_metadata`. Any other failed call is an error.
    ///
    /// The function never closes the library: the caller is a process that ends
    /// after the read.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::LibraryLoad` when the library does not load. Returns
    /// `LoaderError::MetadataExtraction` when the library has no plugin, or a
    /// metadata call fails. The function also fails when the plugin interface
    /// version does not match.
    pub fn describe_library(
        library_path: &Path,
    ) -> Result<crate::registry::package_description::PackageDescription, LoaderError> {
        use crate::computation_graph::packaging_bridge::{
            call_get_constructor_metadata, call_get_reactor_metadata, call_get_trigger_metadata,
        };
        use crate::registry::package_description::{PackageDescription, RustLibraryMetadata};

        let loaded = crate::registry::loader::load_native_library(library_path).map_err(
            |e: crate::registry::loader::NativeLoadError| LoaderError::LibraryLoad {
                path: library_path.to_string_lossy().to_string(),
                error: e.to_string(),
            },
        )?;
        let plugin =
            loaded
                .plugins
                .into_iter()
                .next()
                .ok_or_else(|| LoaderError::MetadataExtraction {
                    reason: "Plugin library contains no plugins".to_string(),
                })?;
        // CLOACINA-T-1085: no call into a library of another interface.
        check_loaded_interface(&plugin, library_path)?;
        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        let tasks: cloacina_workflow_plugin::PackageTasksMetadata = handle
            .call_method(cloacina_workflow_plugin::METHOD_GET_TASK_METADATA, &())
            .map_err(|e| LoaderError::MetadataExtraction {
                reason: format!("Failed to call get_task_metadata: {}", e),
            })?;

        let iface: Result<
            cloacina_workflow_plugin::InputInterfaceDescriptor,
            fidius_host::CallError,
        > = handle.call_method(cloacina_workflow_plugin::METHOD_GET_INPUT_INTERFACE, &());
        let mut declared_params: Vec<cloacina_api_types::InputSlot> = Vec::new();
        let mut declared_surfaces: Vec<cloacina_api_types::DeclaredSurface> = Vec::new();
        match iface {
            Ok(desc) => {
                for e in desc.entries {
                    let slots =
                        serde_json::from_str::<Vec<cloacina_api_types::InputSlot>>(&e.slots_json)
                            .unwrap_or_default();
                    if e.surface_kind == "workflow" {
                        declared_params.extend(slots);
                    } else {
                        declared_surfaces.push(cloacina_api_types::DeclaredSurface {
                            kind: e.surface_kind,
                            name: e.surface_name,
                            slots,
                        });
                    }
                }
            }
            Err(fidius_host::CallError::NotImplemented { .. }) => {}
            Err(e) => {
                tracing::warn!(
                    "get_input_interface failed: {:?}; treating as no declared interface",
                    e
                );
            }
        }

        let graph = graph_metadata_of(
            handle.call_method::<(), cloacina_workflow_plugin::GraphPackageMetadata>(
                cloacina_workflow_plugin::METHOD_GET_GRAPH_METADATA,
                &(),
            ),
        )?;

        let extraction = |reason: String| LoaderError::MetadataExtraction { reason };
        let reactors = call_get_reactor_metadata(&handle).map_err(extraction)?;
        let triggers = call_get_trigger_metadata(&handle).map_err(extraction)?;
        let constructors = call_get_constructor_metadata(&handle).map_err(extraction)?;

        let triggerless: Result<
            Vec<cloacina_workflow_plugin::TriggerlessGraphMetadataEntry>,
            fidius_host::CallError,
        > = handle.call_method(
            cloacina_workflow_plugin::METHOD_GET_TRIGGERLESS_GRAPH_METADATA,
            &(),
        );
        let triggerless_graphs = match triggerless {
            Ok(v) => v,
            Err(fidius_host::CallError::NotImplemented { .. }) => Vec::new(),
            Err(e) => {
                return Err(LoaderError::MetadataExtraction {
                    reason: format!("get_triggerless_graph_metadata failed: {:?}", e),
                });
            }
        };

        // Never close the library: closing it corrupts the `inventory` list
        // (see the struct docs), and this process ends after the read.
        std::mem::forget(handle);

        Ok(PackageDescription::from_rust_library(RustLibraryMetadata {
            tasks,
            declared_params,
            declared_surfaces,
            graph,
            reactors,
            triggers,
            triggerless_graphs,
            constructors,
        }))
    }

    /// Get the path of the temporary directory. Only tests use it: production
    /// code does not read the temp directory of the loader.
    #[cfg(test)]
    pub fn temp_dir(&self) -> &Path {
        self.temp_dir.path()
    }

    /// Check that a package has the required symbols: load it through
    /// fidius-host.
    ///
    /// When the library loads, fidius has checked the plugin registry, and the
    /// function returns `["fidius_get_registry"]`. When the load fails, it
    /// returns the error. The function never closes the library.
    #[cfg(test)]
    pub(crate) async fn validate_package_symbols(
        &self,
        package_data: &[u8],
    ) -> Result<Vec<String>, LoaderError> {
        let library_extension = get_library_extension();
        let temp_path = self
            .temp_dir
            .path()
            .join(format!("validation_package.{}", library_extension));
        fs::write(&temp_path, package_data)
            .await
            .map_err(|e| LoaderError::FileSystem {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            })?;

        // Load via fidius-host — if this succeeds the plugin is valid.
        // Keep the loaded library alive to prevent dlclose.
        let loaded = crate::registry::loader::load_native_library(&temp_path).map_err(
            |e: crate::registry::loader::NativeLoadError| LoaderError::LibraryLoad {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            },
        )?;
        // Prevent dlclose by keeping the library handle alive
        std::mem::forget(loaded);

        // Return the fidius registry symbol
        Ok(vec!["fidius_get_registry".to_string()])
    }
}

#[cfg(feature = "test-support")]
impl PackageLoader {
    /// Set the plugin interface version that the loader opens. The default is
    /// the [`crate::fleet::PLUGIN_INTERFACE_VERSION`] of this build. A loader
    /// with another version refuses every library of this build, as this build
    /// refuses a library of another version. Tests use it (CLOACINA-T-1209).
    pub fn loading_plugin_interface(mut self, version: u32) -> Self {
        self.plugin_interface = version;
        self
    }
}

impl Default for PackageLoader {
    fn default() -> Self {
        Self::new().expect("Failed to create default PackageLoader")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin_error(code: &str, message: &str) -> fidius_host::CallError {
        fidius_host::CallError::Plugin(fidius_core::PluginError {
            code: code.to_string(),
            message: message.to_string(),
            details: None,
        })
    }

    /// CLOACINA-T-1153: "no graph" is `None`. Any other failure of the graph
    /// call is an error, so a package of two graphs does not load without
    /// them.
    #[test]
    fn a_failed_graph_call_is_an_error_unless_the_package_has_no_graph() {
        assert!(
            graph_metadata_of(Err(plugin_error(
                "NOT_SUPPORTED",
                "Package declares no computation graph"
            )))
            .unwrap()
            .is_none()
        );
        assert!(
            graph_metadata_of(Err(fidius_host::CallError::NotImplemented { bit: 2 }))
                .unwrap()
                .is_none()
        );

        let err = graph_metadata_of(Err(plugin_error(
            "MULTIPLE_GRAPHS",
            "Package declares 2 computation graphs",
        )))
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("Package declares 2 computation graphs"),
            "{err}"
        );
        assert!(err.contains("MULTIPLE_GRAPHS"), "{err}");

        let err = graph_metadata_of(Err(fidius_host::CallError::Deserialization(
            "bad bytes".to_string(),
        )))
        .unwrap_err()
        .to_string();
        assert!(err.contains("bad bytes"), "{err}");
    }

    /// Make binary data that is not a library.
    fn create_invalid_binary_data() -> Vec<u8> {
        b"This is not a valid ELF file".to_vec()
    }

    /// Make a mock binary that starts like an ELF file, for the tests.
    fn create_mock_elf_data(size: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(size);

        // ELF magic number
        data.extend_from_slice(b"\x7fELF");
        data.extend_from_slice(&[0x02, 0x01, 0x01, 0x00]);

        while data.len() < 64 {
            data.push(0x00);
        }

        for i in 64..size {
            data.push((i % 256) as u8);
        }

        data
    }

    #[tokio::test]
    async fn test_package_loader_creation() {
        let loader = PackageLoader::new().expect("Failed to create PackageLoader");
        assert!(loader.temp_dir().exists());
        assert!(loader.temp_dir().is_dir());
    }

    #[tokio::test]
    async fn test_package_loader_default() {
        let loader = PackageLoader::default();
        assert!(loader.temp_dir().exists());
    }

    #[tokio::test]
    async fn test_extract_metadata_with_invalid_elf() {
        let loader = PackageLoader::new().unwrap();
        let invalid_data = create_invalid_binary_data();

        let result = loader.extract_metadata(&invalid_data).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            LoaderError::LibraryLoad { path, error } => {
                let library_extension = get_library_extension();
                assert!(path.contains(&format!(".{}", library_extension)));
                assert!(path.contains("pkg_"));
                assert!(!error.is_empty());
            }
            other => panic!("Expected LibraryLoad error, got: {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_extract_metadata_with_empty_data() {
        let loader = PackageLoader::new().unwrap();
        let empty_data = Vec::new();

        let result = loader.extract_metadata(&empty_data).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            LoaderError::LibraryLoad { .. } => {}
            other => panic!("Expected LibraryLoad error, got: {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_extract_metadata_with_large_invalid_data() {
        let loader = PackageLoader::new().unwrap();
        let large_invalid_data = vec![0xAB; 1024 * 1024]; // 1MB of invalid data

        let result = loader.extract_metadata(&large_invalid_data).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            LoaderError::LibraryLoad { .. } => {}
            other => panic!("Expected LibraryLoad error, got: {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_validate_package_symbols_with_invalid_data() {
        let loader = PackageLoader::new().unwrap();
        let invalid_data = create_invalid_binary_data();

        let result = loader.validate_package_symbols(&invalid_data).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            LoaderError::LibraryLoad { .. } => {}
            other => panic!("Expected LibraryLoad error, got: {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_validate_package_symbols_with_empty_data() {
        let loader = PackageLoader::new().unwrap();
        let empty_data = Vec::new();

        let result = loader.validate_package_symbols(&empty_data).await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_temp_dir_isolation() {
        let loader1 = PackageLoader::new().unwrap();
        let loader2 = PackageLoader::new().unwrap();

        assert_ne!(loader1.temp_dir(), loader2.temp_dir());
        assert!(loader1.temp_dir().exists());
        assert!(loader2.temp_dir().exists());
    }

    #[tokio::test]
    async fn test_concurrent_package_loading() {
        use std::sync::Arc;
        use tokio::task;

        let loader = Arc::new(PackageLoader::new().unwrap());
        let mut handles = Vec::new();

        for i in 0..5 {
            let loader_clone = Arc::clone(&loader);
            let handle = task::spawn(async move {
                let mut test_data = create_invalid_binary_data();
                test_data.push(i);

                let result = loader_clone.extract_metadata(&test_data).await;
                assert!(result.is_err());
                i
            });
            handles.push(handle);
        }

        for handle in handles {
            let task_id = handle.await.expect("Task should complete");
            assert!(task_id < 5);
        }
    }

    #[tokio::test]
    async fn test_file_system_operations() {
        let loader = PackageLoader::new().unwrap();
        let test_data = create_mock_elf_data(512);

        let result = loader.extract_metadata(&test_data).await;

        assert!(result.is_err());
        assert!(loader.temp_dir().exists());
        assert!(loader.temp_dir().is_dir());
    }

    #[tokio::test]
    async fn test_error_types_and_messages() {
        let loader = PackageLoader::new().unwrap();

        let result = loader.extract_metadata(b"invalid").await;
        assert!(result.is_err());

        let error = result.unwrap_err();
        match &error {
            LoaderError::LibraryLoad { path, error: msg } => {
                let library_extension = get_library_extension();
                assert!(path.contains(&format!(".{}", library_extension)));
                assert!(!msg.is_empty());
            }
            other => panic!("Expected LibraryLoad error, got: {:?}", other),
        }

        let error_string = format!("{}", error);
        assert!(error_string.contains("Failed to load library"));
    }

    #[tokio::test]
    async fn test_package_loader_memory_safety() {
        for _ in 0..100 {
            let loader = PackageLoader::new().unwrap();
            let test_data = vec![0x7f, 0x45, 0x4c, 0x46];
            let _ = loader.extract_metadata(&test_data).await;
        }
    }

    #[tokio::test]
    async fn test_temp_directory_cleanup() {
        let _temp_path = {
            let loader = PackageLoader::new().unwrap();
            let path = loader.temp_dir().to_path_buf();
            assert!(path.exists());
            path
        };
    }

    #[test]
    fn test_package_loader_sync_creation() {
        let result = PackageLoader::new();
        assert!(result.is_ok());

        let loader = result.unwrap();
        assert!(loader.temp_dir().exists());
    }

    #[test]
    fn test_get_library_extension() {
        let extension = get_library_extension();

        if cfg!(target_os = "windows") {
            assert_eq!(extension, "dll");
        } else if cfg!(target_os = "macos") {
            assert_eq!(extension, "dylib");
        } else {
            assert_eq!(extension, "so");
        }
    }
}
