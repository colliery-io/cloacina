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

//! The load and the unload of packages, and the registration of their tasks and workflows.

use tracing::{debug, error, info, warn};

use super::{PackageState, RegistryReconciler};
use crate::Runtime;
use crate::python_runtime::PythonRuntime;
use crate::registry::error::{LoaderError, RegistryError};
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};
use crate::task::TaskNamespace;
use std::sync::Arc;

/// Parses the `poll_interval` string of trigger metadata as a humantime
/// duration (for example "5s", "500ms", "1m"). Returns `None` for a value
/// that does not parse. The callers then use a safe constant.
/// `step_load_custom_triggers` uses it for the FFI trigger adapters of packaged
/// cdylibs. The cdylib serializes the duration as a string in `TriggerPackageMetadata`.
pub(super) fn parse_humantime_duration(s: &str) -> Option<std::time::Duration> {
    let trimmed = s.trim();
    if let Some(num) = trimmed.strip_suffix("ms") {
        num.trim()
            .parse::<u64>()
            .ok()
            .map(std::time::Duration::from_millis)
    } else if let Some(num) = trimmed.strip_suffix('s') {
        num.trim()
            .parse::<u64>()
            .ok()
            .map(std::time::Duration::from_secs)
    } else if let Some(num) = trimmed.strip_suffix('m') {
        num.trim()
            .parse::<u64>()
            .ok()
            .map(|m| std::time::Duration::from_secs(m * 60))
    } else if let Some(num) = trimmed.strip_suffix('h') {
        num.trim()
            .parse::<u64>()
            .ok()
            .map(|h| std::time::Duration::from_secs(h * 3600))
    } else {
        trimmed
            .parse::<u64>()
            .ok()
            .map(std::time::Duration::from_secs)
    }
}

/// Writes the cdylib bytes to a temp path and opens the library with fidius
/// (dlopen). The returned `PluginHandle` keeps the library open. Drop it to
/// release the library. `step_load_custom_triggers` uses it to register FFI
/// `Trigger` adapters for packaged cdylibs. The inventory submissions of such a
/// cdylib do not reach the `inventory::iter` of the host, because of the
/// linker boundary.
fn load_plugin_handle_from_bytes(library_data: &[u8]) -> Result<fidius_host::PluginHandle, String> {
    use std::io::Write;
    let library_extension = crate::registry::loader::package_loader::get_library_extension();
    let temp_dir = tempfile::TempDir::new().map_err(|e| format!("temp dir: {}", e))?;
    let temp_path = temp_dir
        .path()
        .join(format!("trigger_plugin.{}", library_extension));
    {
        let mut f =
            std::fs::File::create(&temp_path).map_err(|e| format!("create temp library: {}", e))?;
        f.write_all(library_data)
            .map_err(|e| format!("write temp library: {}", e))?;
    }
    let loaded = crate::registry::loader::load_native_library(&temp_path)
        .map_err(|e| format!("dlopen failed: {}", e))?;
    // CLOACINA-T-1099: the trigger's log lines go to this process's log.
    crate::registry::loader::package_loader::bind_engine_log(&loaded, &temp_path);
    let plugin = loaded
        .plugins
        .into_iter()
        .next()
        .ok_or_else(|| "library exposes no fidius plugins".to_string())?;
    // CLOACINA-T-1209: no trigger call into a library of another interface.
    crate::registry::plugin_interface::check_plugin_interface(plugin.info.interface_version)?;
    let handle = fidius_host::PluginHandle::from_loaded(plugin);
    // Leak the temp_dir so the file path stays valid for the lifetime
    // of the dlopen handle. The OS reclaims on process exit; for the
    // long-running daemon/server use case this matches the intended
    // load lifecycle (one tempdir per package, dropped on full process
    // restart).
    std::mem::forget(temp_dir);
    Ok(handle)
}

/// Returns the reason that a computation graph did not load into the scheduler
/// (CLOACINA-T-1153). Each such error fails the package load. For a graph whose
/// reactor runs with a different contract (CLOACINA-T-1135), the reason also gives the fix.
fn graph_load_reason(graph: &str, error: &str) -> String {
    if error.contains("different contract") {
        format!(
            "computation graph '{graph}' cannot bind to its reactor: {error}. A reactor of \
             another package keeps its own input strategy; give the graph the same \
             `input_strategy` in package.toml"
        )
    } else {
        format!("computation graph '{graph}' cannot be loaded: {error}")
    }
}

/// Returns the reason for the refusal of a subscriber whose accumulators are
/// not all in the contract of its upstream reactor (CLOACINA-T-1262).
fn outside_contract_reason(
    graph: &str,
    upstream_reactor: &str,
    missing: &[String],
    upstream_accumulators: &[String],
) -> String {
    format!(
        "computation graph '{graph}' subscribes to reactor '{upstream_reactor}' but declares \
         accumulator(s) {missing:?} that are not part of the upstream reactor's contract \
         (upstream declares {upstream_accumulators:?})"
    )
}

/// Returns the names of the reactors of a package view.
fn reactor_names_of(view: &PackageLoadView) -> Vec<String> {
    view.reactors.iter().map(|r| r.name.clone()).collect()
}

/// The rollback of a failed package load (CLOACINA-T-0918, CLOACINA-T-1057,
/// CLOACINA-T-1119). The load phases record in it what a failure must undo,
/// and [`undo`](Self::undo) undoes it in the reverse order of the phases.
struct LoadRollback {
    /// The schedule rows that existed before the load. The undo keeps them,
    /// because the load did not make them (CLOACINA-T-1057).
    existing_schedule_ids: std::collections::HashSet<String>,
    /// Each schedule id that a phase of the load got.
    created_schedule_ids: Vec<String>,
}

impl LoadRollback {
    /// Undoes the phases of a failed load: first the schedule rows that the
    /// load made, then the signature that the signature phase recorded.
    async fn undo(&self, reconciler: &RegistryReconciler, metadata: &WorkflowMetadata) {
        if !self.created_schedule_ids.is_empty() {
            reconciler
                .rollback_schedule_rows(
                    metadata,
                    &self.created_schedule_ids,
                    &self.existing_schedule_ids,
                )
                .await;
        }
        reconciler
            .loaded_signatures
            .write()
            .await
            .remove(&metadata.id);
    }
}

/// What the load phases after the manifest read from the package.
struct LoadInput<'a> {
    metadata: &'a WorkflowMetadata,
    manifest: &'a cloacina_workflow_plugin::CloacinaMetadata,
    /// The bytes of the source archive.
    package_data: &'a [u8],
    /// The temporary directory of the load. The Python imports stage here.
    work_dir: &'a std::path::Path,
    /// The load is of the tasks of an earlier version, for its runs
    /// (CLOACINA-T-1639).
    earlier_version: bool,
}

/// The compiled library of a package that the load selected for this host
/// (CLOACINA-T-0905).
struct PackageLibrary {
    /// The library bytes. `None` when the registry holds no library.
    bytes: Option<Vec<u8>>,
    /// Which artifact the bytes come from, for the error messages.
    provenance: String,
    /// The target triple of this host.
    host_triple: String,
}

/// What the language phase of a load registered.
#[derive(Default)]
struct LoadedParts {
    task_namespaces: Vec<TaskNamespace>,
    workflow_name: Option<String>,
    builder_workflows: Vec<String>,
    trigger_names: Vec<String>,
    /// The reactor-bound graph of a Rust package, or the Python graph of
    /// step 7.
    graph_name: Option<String>,
    reactor_subscriptions: Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>,
    triggerless_graph_names: Vec<String>,
    /// The reactors of a Rust package, from its FFI metadata.
    rust_reactor_names: Vec<String>,
}

/// Load phase (steps 1 and 2): writes the archive to a temporary directory
/// and unpacks it. Returns the directory, which the load keeps until it
/// ends, and the directory of the unpacked source.
async fn unpack_package(
    metadata: &WorkflowMetadata,
    package_data: &[u8],
) -> Result<(tempfile::TempDir, std::path::PathBuf), RegistryError> {
    // --- Step 1: write archive to a temp file ---
    let work_dir = tempfile::TempDir::new().map_err(|e| RegistryError::RegistrationFailed {
        message: format!("Failed to create temp dir: {}", e),
    })?;

    let archive_path = work_dir.path().join(format!(
        "{}-{}.cloacina",
        metadata.package_name, metadata.version
    ));

    tokio::fs::write(&archive_path, package_data)
        .await
        .map_err(|e| RegistryError::RegistrationFailed {
            message: format!("Failed to write archive to temp file: {}", e),
        })?;

    // --- Step 2: unpack archive ---
    let extract_dir = work_dir.path().join("source");
    tokio::fs::create_dir_all(&extract_dir).await.map_err(|e| {
        RegistryError::RegistrationFailed {
            message: format!("Failed to create extract dir: {}", e),
        }
    })?;

    let source_dir = tokio::task::spawn_blocking(move || {
        cloacina_workflow_plugin::unpack_limit::unpack_package(&archive_path, &extract_dir).map_err(
            |e| RegistryError::RegistrationFailed {
                message: format!("Failed to unpack source archive: {}", e),
            },
        )
    })
    .await
    .map_err(|e| RegistryError::RegistrationFailed {
        message: format!("spawn_blocking failed during unpack: {}", e),
    })??;
    Ok((work_dir, source_dir))
}

/// Load phase (step 3): reads and checks the manifest of the unpacked
/// package.
///
/// T-E / COLLIERY-I-0101: `#[serde(deny_unknown_fields)]` on CloacinaMetadata
/// makes legacy `package_type` and `[[triggers]]` keys hard-error at
/// deserialization. The error gets a migration hint, so users see what to
/// change rather than the raw "unknown field" message.
async fn read_manifest(
    metadata: &WorkflowMetadata,
    source_dir: std::path::PathBuf,
) -> Result<
    cloacina_workflow_plugin::PackageManifest<cloacina_workflow_plugin::CloacinaMetadata>,
    RegistryError,
> {
    let pkg_name_for_err = metadata.package_name.clone();
    tokio::task::spawn_blocking(move || {
        cloacina_workflow_plugin::manifest::load_resolved_manifest(&source_dir).map_err(|e| {
            let raw = e.to_string();
            RegistryError::RegistrationFailed {
                message: format!(
                    "Failed to load package.toml for {}: {}{}",
                    pkg_name_for_err,
                    raw,
                    manifest_migration_hint(&raw)
                ),
            }
        })
    })
    .await
    .map_err(|e| RegistryError::RegistrationFailed {
        message: format!("spawn_blocking failed during manifest load: {}", e),
    })?
}

/// The migration hint for a manifest error that names a removed key.
fn manifest_migration_hint(raw: &str) -> &'static str {
    if raw.contains("package_type") {
        " — `package_type` was removed in CLOACI-I-0102; primitives are now \
     self-declared via the unified `cloacina::package!()` shell macro and \
     per-primitive macros (`#[workflow]`, `#[reactor]`, `#[trigger]`, \
     `#[computation_graph]`)"
    } else if raw.contains("triggers") {
        " — `[[triggers]]` in package.toml was removed in CLOACI-I-0102; declare \
     workflow → trigger subscriptions via `#[workflow(triggers = [...])]` on \
     the workflow module instead"
    } else {
        ""
    }
}

/// What the runtime held before the import of a Python package
/// (CLOACINA-T-1631, CLOACINA-T-1642). The import puts the tasks, the
/// workflow, the triggers, the reactors and the graph of the package into the
/// runtime. When the load fails,
/// [`undo_python_import`](RegistryReconciler::undo_python_import) takes out
/// each one that is not in this record.
struct RuntimeBeforeImport {
    tasks: std::collections::HashSet<TaskNamespace>,
    workflows: std::collections::HashSet<String>,
    triggers: std::collections::HashSet<String>,
    reactors: std::collections::HashSet<String>,
    graphs: std::collections::HashSet<String>,
}

impl RuntimeBeforeImport {
    fn of(runtime: &Runtime) -> Self {
        Self {
            tasks: runtime.task_namespaces().into_iter().collect(),
            workflows: runtime.workflow_names().into_iter().collect(),
            triggers: runtime.trigger_names().into_iter().collect(),
            reactors: runtime.reactor_names().into_iter().collect(),
            graphs: runtime.computation_graph_names().into_iter().collect(),
        }
    }
}

/// The result of the reactor step of an unload.
#[derive(Default)]
struct ReactorUnload {
    /// The reactors that the scheduler took down, and the reactors that the
    /// scheduler did not have.
    unloaded: Vec<String>,
    /// The first refusal of the scheduler, as the error of the unload.
    refusal: Option<String>,
}

impl ReactorUnload {
    /// Records the answer of the scheduler for one reactor of the package.
    fn record(
        &mut self,
        package_state: &PackageState,
        reactor_name: &str,
        outcome: Result<(), String>,
    ) {
        let e = match outcome {
            Ok(()) => {
                debug!(
                    "Reactor '{}' unloaded for package {}",
                    reactor_name, package_state.metadata.package_name
                );
                self.unloaded.push(reactor_name.to_string());
                return;
            }
            Err(e) => e,
        };
        // Bundled-form CG packages: the reactor was already torn down by
        // `unload_graph` when this package was the last subscriber. Treat
        // "not loaded" as a clean no-op — and still drop the runtime
        // constructor.
        if e.contains("not loaded") {
            self.unloaded.push(reactor_name.to_string());
            return;
        }
        warn!(
            "Failed to unload reactor '{}' from package {}: {}",
            reactor_name, package_state.metadata.package_name, e
        );
        if self.refusal.is_none() {
            // CLOACINA-T-1242: drop the scheduler's advice; this one says
            // what to do with packages.
            let detail = e
                .strip_suffix(
                    crate::computation_graph::scheduler::ComputationGraphScheduler::UNBIND_ADVICE,
                )
                .unwrap_or(&e);
            self.refusal = Some(format!(
                "package '{}' owns reactor '{}' which has bound subscribers \
                 from another package: {}; unload subscribers first",
                package_state.metadata.package_name, reactor_name, detail
            ));
        }
    }
}

impl RegistryReconciler {
    /// Loads a package into the global registries.
    ///
    /// The compiler (COLLIERY-I-0096) runs all `cargo build` calls, so the
    /// reconciler compiles nothing. It does these steps:
    /// 1. It gets the source archive and the compiled cdylib (`compiled_data`)
    ///    from the workflow registry. `get_workflow` returns only packages
    ///    with `build_status = 'success'`.
    /// 2. It unpacks the source to read the manifest and, for Python, the tasks.
    /// 3. It loads by language: for Rust it gives `compiled_data` to fidius
    ///    FFI, and for Python it imports the source.
    ///
    /// In [`PackageLoadMode::MetadataOnly`](super::PackageLoadMode::MetadataOnly),
    /// it registers the package from its metadata document in place of step 3.
    /// When the load fails, it deletes the schedule rows that the load made.
    pub(super) async fn load_package(
        &self,
        metadata: WorkflowMetadata,
    ) -> Result<(), RegistryError> {
        // CLOACINA-T-0918: early load steps persist schedule rows (cron +
        // poll) through the CronWorkflowRegistrar. If a LATER step fails,
        // the package never becomes tracked, `unload_package` never runs
        // for it, and those rows are orphaned ghosts that keep firing /
        // showing in the Triggers view. Collect every schedule id the load
        // gets and roll back the ones it made on any failure.
        //
        // CLOACINA-T-1057: the register calls are upserts, so a re-load
        // gets the id of a row that already exists. That row holds
        // `last_run_at` / `next_run_at`; the rollback must leave it. The
        // ids that exist before the load tell the two apart.
        let mut rollback = LoadRollback {
            existing_schedule_ids: self.schedule_ids_before_load(&metadata).await?,
            created_schedule_ids: Vec::new(),
        };
        let result = self
            .load_package_inner(metadata.clone(), &mut rollback.created_schedule_ids)
            .await;
        if result.is_err() {
            rollback.undo(self, &metadata).await;
        }
        result
    }

    /// Returns the ids of the schedule rows that exist before a load starts
    /// (CLOACINA-T-1057). With no registrar, the set is empty, because the load
    /// then writes no row. When the read of the rows fails, the load does not
    /// start. So it writes nothing that it cannot roll back safely.
    pub(super) async fn schedule_ids_before_load(
        &self,
        metadata: &WorkflowMetadata,
    ) -> Result<std::collections::HashSet<String>, RegistryError> {
        let Some(registrar) = self.cron_registrar.as_ref() else {
            return Ok(std::collections::HashSet::new());
        };
        registrar
            .existing_schedule_ids()
            .await
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!(
                    "Package {} v{}: failed to read the existing schedule rows before the load: {}",
                    metadata.package_name, metadata.version, e
                ),
            })
    }

    /// Deletes, as well as it can, the schedule rows that a failed load made
    /// (CLOACINA-T-0918). It does the same as the schedule cleanup of the unload.
    /// It logs a failure and does not return it, because the load error is the
    /// main signal. It keeps a row in `existing_before_load`, because this load
    /// did not make it (CLOACINA-T-1057).
    // Cognitive complexity 26 (limit 25), 5 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn rollback_schedule_rows(
        &self,
        metadata: &WorkflowMetadata,
        schedule_ids: &[String],
        existing_before_load: &std::collections::HashSet<String>,
    ) {
        let Some(registrar) = self.cron_registrar.as_ref() else {
            // Ids can only exist if a registrar was attached during the
            // load, so this is unreachable in practice — but degrade loudly.
            warn!(
                "Package {} v{}: {} schedule row(s) created by a failed load but no \
                 registrar attached for rollback — rows may stay live in the DB",
                metadata.package_name,
                metadata.version,
                schedule_ids.len()
            );
            return;
        };
        let mut dropped = 0usize;
        let mut kept = 0usize;
        for schedule_id in schedule_ids {
            if existing_before_load.contains(schedule_id) {
                kept += 1;
                continue;
            }
            match registrar.unregister_cron_workflow(schedule_id).await {
                Ok(()) => dropped += 1,
                Err(e) => warn!(
                    "Package {} v{}: failed to roll back schedule '{}' after failed load: {}",
                    metadata.package_name, metadata.version, schedule_id, e
                ),
            }
        }
        info!(
            "Package {} v{}: rolled back {}/{} schedule row(s) after failed load, \
             kept {} that existed before it",
            metadata.package_name,
            metadata.version,
            dropped,
            schedule_ids.len() - kept,
            kept
        );
    }

    /// Runs the phases of a package load in order. Each phase is one function.
    ///
    /// The first phases get the package, check its signature, unpack it, read
    /// its manifest and apply the host settings. In
    /// [`PackageLoadMode::MetadataOnly`](super::PackageLoadMode::MetadataOnly),
    /// the load then registers the package from its document. In the other
    /// mode, the next phases select the library and load the parts of the
    /// language. Then they load the graph of the manifest and record the
    /// package.
    ///
    /// Invariants: a phase starts only when the phases before it passed. Each
    /// schedule id that a phase gets goes into `created_schedule_ids`. When a
    /// phase fails, [`load_package`](Self::load_package) undoes these ids and
    /// the signature. A phase that refuses the package removes from the
    /// runtime what that phase registered. Then it returns the error.
    ///
    /// Errors: [`RegistryError::PackageNotFound`] when the registry does not
    /// hold the package. [`RegistryError::RegistrationFailed`] when a phase
    /// fails or refuses the package. A refusal records its reason in the
    /// registry. A registry error of a phase goes back unchanged.
    ///
    /// Locking: a phase holds no lock across an `await` of another phase. The
    /// signature phase takes the `loaded_signatures` write lock. The graph
    /// phases take the `graph_scheduler` read lock. The last phase takes the
    /// `loaded_packages` write lock. Each phase holds its lock for one step.
    // Cognitive complexity 26 (limit 25), 12 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn load_package_inner(
        &self,
        metadata: WorkflowMetadata,
        created_schedule_ids: &mut Vec<String>,
    ) -> Result<(), RegistryError> {
        debug!(
            "Loading package: {} v{}",
            metadata.package_name, metadata.version
        );
        let loaded_workflow = self.fetch_package(&metadata).await?;
        self.check_load_signature(&metadata, &loaded_workflow.package_data)
            .await?;
        let (work_dir, source_dir) =
            unpack_package(&metadata, &loaded_workflow.package_data).await?;
        let cloacina_manifest = read_manifest(&metadata, source_dir).await?;
        debug!(
            "Package manifest loaded: {} v{} language={}",
            cloacina_manifest.package.name,
            cloacina_manifest.package.version,
            cloacina_manifest.metadata.language
        );
        self.apply_host_settings(&metadata, &cloacina_manifest.metadata)
            .await?;

        // CLOACINA-T-1075: a server with no single trust registers the package
        // from the document its compiler stored. The phases above read data
        // only (the archive and its manifest); from here the in-process path
        // opens the library or imports the module, so it is not taken.
        if self.config.package_load_mode == super::PackageLoadMode::MetadataOnly {
            return self
                .load_package_from_document(
                    &metadata,
                    &cloacina_manifest.metadata,
                    created_schedule_ids,
                )
                .await;
        }

        let input = LoadInput {
            metadata: &metadata,
            manifest: &cloacina_manifest.metadata,
            package_data: &loaded_workflow.package_data,
            work_dir: work_dir.path(),
            earlier_version: false,
        };
        let library = self
            .select_library(&metadata, loaded_workflow.compiled_data.clone())
            .await?;
        // CLOACINA-T-1631, CLOACINA-T-1642: the import of a Python package
        // puts its parts into the runtime. A load that fails takes them out
        // again. A trigger that stayed would not be new to the load of the
        // next version, which would register no schedule for it. A workflow
        // that stayed could start a run on the code of the failed version,
        // and the next version would take in each task that stayed.
        let before_import = self
            .runtime
            .as_deref()
            .filter(|_| input.manifest.language == "python")
            .map(RuntimeBeforeImport::of);
        let loaded = self
            .load_parts_and_record(&input, &library, created_schedule_ids)
            .await;
        if loaded.is_err()
            && let Some(before) = &before_import
        {
            self.undo_python_import(before, &metadata).await;
        }
        loaded
    }

    /// Loads the tasks of a package version, and no other part of it
    /// (CLOACINA-T-1639). They register in the runtime of this reconciler. For
    /// a Rust package, they are the tasks of the library and its constructor
    /// nodes. For a Python package, the function imports the workflow module.
    pub(super) async fn load_tasks_only(
        &self,
        version: crate::registry::types::LoadedWorkflow,
    ) -> Result<(), RegistryError> {
        let metadata = &version.metadata;
        let (work_dir, source_dir) = unpack_package(metadata, &version.package_data).await?;
        let manifest = read_manifest(metadata, source_dir).await?.metadata;
        if manifest.language == "python" {
            self.import_python_workflow(&LoadInput {
                metadata,
                manifest: &manifest,
                package_data: &version.package_data,
                work_dir: work_dir.path(),
                earlier_version: true,
            })
            .await?;
            return Ok(());
        }
        let library = self.select_library(metadata, version.compiled_data).await?;
        let library_data = library
            .bytes
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: format!(
                    "Rust package {} v{} has no library for '{}'",
                    metadata.package_name, metadata.version, library.host_triple
                ),
            })?;
        self.step_load_constructor_nodes(metadata, &library_data, None)
            .await?;
        self.register_package_tasks(metadata, &library_data).await?;
        Ok(())
    }

    /// Takes out of the runtime each part that the import of a Python package
    /// registered, after its load failed (CLOACINA-T-1642). A part that
    /// `before` has stays: the import did not add it. A task comes out only
    /// when it is of the tenant of this reconciler, because the tenants of a
    /// server share the task registry. A reactor that the load started also
    /// comes out of the graph scheduler.
    async fn undo_python_import(&self, before: &RuntimeBeforeImport, metadata: &WorkflowMetadata) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        for name in runtime.workflow_names() {
            if !before.workflows.contains(&name) {
                runtime.unregister_workflow(&name);
            }
        }
        for namespace in runtime.task_namespaces() {
            if namespace.tenant_id == self.config.default_tenant_id
                && !before.tasks.contains(&namespace)
            {
                runtime.unregister_task(&namespace);
            }
        }
        for name in runtime.trigger_names() {
            if !before.triggers.contains(&name) {
                runtime.unregister_trigger(&name);
            }
        }
        for name in runtime.computation_graph_names() {
            if !before.graphs.contains(&name) {
                runtime.unregister_computation_graph(&name);
            }
        }
        let reactors: Vec<String> = runtime
            .reactor_names()
            .into_iter()
            .filter(|name| !before.reactors.contains(name))
            .collect();
        self.unload_reactors_of_refused_load(metadata, &reactors)
            .await;
        for name in &reactors {
            runtime.unregister_reactor(name);
        }
    }

    /// The last load phases. They load the parts of the package by its
    /// language and the computation graph of the manifest. Then they record
    /// the loaded package.
    async fn load_parts_and_record(
        &self,
        input: &LoadInput<'_>,
        library: &PackageLibrary,
        created_schedule_ids: &mut Vec<String>,
    ) -> Result<(), RegistryError> {
        let pre_load_reactor_names = self.runtime_reactor_names();
        let pre_load_workflows = self.runtime.as_ref().map(|rt| rt.workflow_names());
        let mut parts = self
            .load_language_parts(input, library, created_schedule_ids)
            .await?;
        // --- Step 7: the computation graph of the manifest ---
        if parts.graph_name.is_none() {
            self.load_graph_of_manifest(input, &mut parts, created_schedule_ids)
                .await?;
        }
        if input.manifest.language == "python" {
            self.add_builder_parts(
                input.metadata,
                &pre_load_workflows.unwrap_or_default(),
                &mut parts,
            );
        }
        self.record_loaded_package(
            input.metadata,
            &input.manifest.language,
            parts,
            &pre_load_reactor_names,
            created_schedule_ids,
        )
        .await
    }

    /// Adds to `parts` what a `WorkflowBuilder` in the Python module of the
    /// package registered (CLOACINA-T-1731). These are the other tasks of the
    /// package, and its workflows that are not in `before`. So the unload
    /// takes them out, and a run of them has a pin to the package version.
    fn add_builder_parts(
        &self,
        metadata: &WorkflowMetadata,
        before: &[String],
        parts: &mut LoadedParts,
    ) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let tenant = &self.config.default_tenant_id;
        for namespace in runtime.task_namespaces() {
            if namespace.tenant_id == *tenant
                && namespace.package_name == metadata.package_name
                && !parts.task_namespaces.contains(&namespace)
            {
                parts.task_namespaces.push(namespace);
            }
        }
        parts.builder_workflows = runtime
            .workflow_names()
            .into_iter()
            .filter(|name| !before.contains(name) && parts.workflow_name.as_ref() != Some(name))
            .filter(|name| Self::package_has_workflow(runtime, &metadata.package_name, name))
            .collect();
    }

    /// `true` when the workflow `name` of the runtime is of `package`.
    fn package_has_workflow(runtime: &Runtime, package: &str, name: &str) -> bool {
        runtime
            .get_workflow(name)
            .is_some_and(|workflow| workflow.package() == package)
    }

    /// Load phase: gets the archive and the compiled library of the package
    /// from the workflow registry.
    async fn fetch_package(
        &self,
        metadata: &WorkflowMetadata,
    ) -> Result<crate::registry::types::LoadedWorkflow, RegistryError> {
        self.registry
            .get_workflow(&metadata.package_name, &metadata.version)
            .await?
            .ok_or_else(|| RegistryError::PackageNotFound {
                package_name: metadata.package_name.clone(),
                version: metadata.version.clone(),
            })
    }

    /// Load phase: the signature check at load (CLOACINA-T-0571,
    /// CLOACINA-T-1062).
    ///
    /// With `require_signatures` on, a package loads only with a stored
    /// signature that a live trusted key verifies (CLOACINA-A-0018). The
    /// upload route makes the same check. This check also refuses a package
    /// that did not come through the upload route. It also refuses a package
    /// after a revoke of its signer. A good signature goes into
    /// `loaded_signatures` (CLOACINA-T-1119). The rollback of a failed load
    /// removes it.
    pub(super) async fn check_load_signature(
        &self,
        metadata: &WorkflowMetadata,
        package_data: &[u8],
    ) -> Result<(), RegistryError> {
        if !self.config.require_signatures {
            return Ok(());
        }
        let org_ids = self.config.signature_org_ids();
        let package_label = format!("{} v{}", metadata.package_name, metadata.version);
        let checked = self
            .registry
            .verify_package_signature(
                package_data,
                &org_ids,
                self.config.signature_trust_database.as_ref(),
            )
            .await
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!("signature check failed for {package_label}: {e}"),
            })?;
        match checked {
            Ok(verified) => {
                crate::security::audit::log_package_load_success(
                    verified.trusted_by,
                    &package_label,
                    &verified.package_hash,
                    Some(&verified.signer_fingerprint),
                    /* signature_verified */ true,
                );
                // CLOACINA-T-1119: kept for the check after a revoke.
                // `load_package` drops it when the load fails later.
                self.loaded_signatures
                    .write()
                    .await
                    .insert(metadata.id, verified);
                Ok(())
            }
            Err(refusal) => {
                let msg = format!(
                    "package {package_label} has no signature that passes the load check \
                     ({}): {}; refusing to load (require_signatures=true)",
                    refusal.code, refusal.reason
                );
                tracing::warn!(
                    package_name = %metadata.package_name,
                    package_version = %metadata.version,
                    tenant_id = %self.config.default_tenant_id,
                    code = refusal.code,
                    "{}",
                    msg
                );
                crate::security::audit::log_package_load_failure(
                    org_ids[0],
                    &package_label,
                    &msg,
                    refusal.code,
                );
                Err(RegistryError::RegistrationFailed { message: msg })
            }
        }
    }

    /// Load phase: refuses a package that the settings of this host do not
    /// run, before any code of the package runs.
    async fn apply_host_settings(
        &self,
        metadata: &WorkflowMetadata,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
    ) -> Result<(), RegistryError> {
        // CLOACINA-T-1229: a host that runs no computation graphs refuses a
        // graph package.
        if let Some(graph_name) = manifest.graph_name.as_deref()
            && let Some(reason) = self.config.no_computation_graphs.as_deref()
        {
            return Err(self
                .refuse_for_host(
                    metadata,
                    &format!("declares the computation graph '{graph_name}'"),
                    reason,
                )
                .await);
        }
        // CLOACINA-T-1230: a host that runs no packages of this language.
        let language_refusal = match manifest.language.as_str() {
            "rust" => self
                .config
                .no_rust_packages
                .as_deref()
                .map(|r| ("is a Rust package", r)),
            "python" => self
                .config
                .no_python_packages
                .as_deref()
                .map(|r| ("is a Python package", r)),
            _ => None,
        };
        if let Some((what, reason)) = language_refusal {
            return Err(self.refuse_for_host(metadata, what, reason).await);
        }
        Ok(())
    }

    /// Load phase: selects the compiled library of the package for this host.
    ///
    /// The compiler service writes `compiled_data` for Rust and mixed
    /// packages. The load uses the artifact of the target of this host when
    /// the registry holds one (CLOACINA-T-0905). Otherwise it uses the
    /// primary build.
    async fn select_library(
        &self,
        metadata: &WorkflowMetadata,
        primary: Option<Vec<u8>>,
    ) -> Result<PackageLibrary, RegistryError> {
        let host_triple = cloacina_fleet_protocol::host_target_triple();
        let per_target_cdylib = self
            .registry
            .get_compiled_data_for_target(&metadata.package_name, &metadata.version, &host_triple)
            .await?;
        // Provenance string woven into load-failure messages so a wrong-arch
        // dlopen failure names WHICH artifact was tried (clear error, not a
        // silent wrong-arch load).
        let provenance = if per_target_cdylib.is_some() {
            format!("per-target artifact for '{host_triple}'")
        } else {
            format!("primary build (no per-target artifact for '{host_triple}')")
        };
        let bytes = match per_target_cdylib {
            Some(bytes) => {
                info!(
                    "Selected per-target cdylib ({} bytes, {}) for {} v{}",
                    bytes.len(),
                    host_triple,
                    metadata.package_name,
                    metadata.version
                );
                Some(bytes)
            }
            None => primary,
        };
        Ok(PackageLibrary {
            bytes,
            provenance,
            host_triple,
        })
    }

    /// The names of the reactors in the runtime now. Empty with no runtime.
    fn runtime_reactor_names(&self) -> std::collections::HashSet<String> {
        self.runtime
            .as_ref()
            .map(|rt| rt.reactor_names().into_iter().collect())
            .unwrap_or_default()
    }

    /// Load phase (steps 4, 5 and 6): loads the parts of the package by its
    /// language. A Python graph package has no parts here; step 7 loads its
    /// graph.
    async fn load_language_parts(
        &self,
        input: &LoadInput<'_>,
        library: &PackageLibrary,
        created_schedule_ids: &mut Vec<String>,
    ) -> Result<LoadedParts, RegistryError> {
        let manifest = input.manifest;
        if manifest.language == "rust" {
            self.load_rust_parts(input, library, created_schedule_ids)
                .await
        } else if manifest.language == "python" && !manifest.has_computation_graph() {
            self.load_python_workflow_parts(input, created_schedule_ids)
                .await
        } else if manifest.language == "python" && manifest.has_computation_graph() {
            // Python CG packages: no workflow tasks to register.
            // The CG import happens in step 7 (Python branch only;
            // Rust CG handled in the unified pipeline).
            Ok(LoadedParts::default())
        } else {
            Err(RegistryError::RegistrationFailed {
                message: format!(
                    "Unsupported package language '{}' for package {} — only 'rust' and 'python' are supported",
                    manifest.language, input.metadata.package_name
                ),
            })
        }
    }

    /// Opens the library of a Rust package and reads its load view.
    ///
    /// A cdylib of a different architecture fails here. The error names the
    /// artifact of the load, so that an operator can find the cause
    /// (CLOACINA-T-0905).
    async fn open_rust_library(
        &self,
        metadata: &WorkflowMetadata,
        library: &PackageLibrary,
    ) -> Result<(Vec<u8>, PackageLoadView), RegistryError> {
        let library_data =
            library
                .bytes
                .clone()
                .ok_or_else(|| RegistryError::RegistrationFailed {
                    message: format!(
                        "Rust package {} v{} has no compiled_data and no per-target \
                     artifact for '{}' — compiler service must produce the cdylib \
                     before the reconciler loads it",
                        metadata.package_name, metadata.version, library.host_triple
                    ),
                })?;
        info!(
            "Loaded compiled cdylib ({} bytes, {}) for {}",
            library_data.len(),
            library.provenance,
            metadata.package_name
        );
        let view = match self.build_view_rust(&library_data).await {
            Ok(view) => view,
            // CLOACINA-T-1153: the library opened and answered with an
            // error: the package is refused with the reason.
            Err(RegistryError::Loader(LoaderError::MetadataExtraction { reason })) => {
                return Err(self.refuse_graph_load(metadata, &[], &reason).await);
            }
            Err(e) => {
                return Err(RegistryError::RegistrationFailed {
                    message: format!(
                        "loading {} v{} from {} failed: {} (host triple '{}'; if this is a \
                     wrong-arch cdylib, ensure the per-target compiler covers this arch)",
                        metadata.package_name,
                        metadata.version,
                        library.provenance,
                        e,
                        library.host_triple
                    ),
                });
            }
        };
        // CLOACINA-T-1229: a reactor or graph the manifest does not name.
        if let Some(reason) = self.config.no_computation_graphs.as_deref()
            && let Some(what) = declared_graph_parts(&view)
        {
            return Err(self.refuse_for_host(metadata, &what, reason).await);
        }
        Ok((library_data, view))
    }

    /// Loads a Rust package in the order of precedence (CLOACINA-T-0554). It
    /// reads one [`PackageLoadView`] from the library. Then it runs the step
    /// helpers in a fixed order.
    ///
    /// The reactor names come from the FFI metadata. The runtime does not see
    /// the inventory of a cdylib that compiles on its own.
    async fn load_rust_parts(
        &self,
        input: &LoadInput<'_>,
        library: &PackageLibrary,
        created_schedule_ids: &mut Vec<String>,
    ) -> Result<LoadedParts, RegistryError> {
        let metadata = input.metadata;
        let (library_data, view) = self.open_rust_library(metadata, library).await?;
        let rust_reactor_names = view.reactors.iter().map(|r| r.name.clone()).collect();

        // Step 0 (CLOACINA-T-0907): stage the package's BUNDLED constructor
        // providers before anything that may consume them spawns. A
        // provider-backed STREAM accumulator consumes a bundled provider from
        // step 3's reactor spawn, with no constructor node in sight. Packages
        // that bundle nothing stage nothing.
        //
        // CLOACINA-T-0925: the staged root is a VALUE, handed to each step
        // that resolves against it, instead of a process-global the next
        // tenant's concurrent load overwrites.
        let provider_root = self.stage_bundled_providers(metadata).await?;

        // Step 1: cron triggers — registered through the attached
        // CronWorkflowRegistrar (no-op when none is wired).
        created_schedule_ids.extend(self.step_load_cron_triggers(metadata, &view).await?);
        // Step 1b: persist poll-trigger schedule rows so the trigger
        // scheduler polls them and they show in the Triggers view (WS-6).
        created_schedule_ids.extend(self.step_persist_poll_schedules(metadata, &view).await?);
        // Step 2: custom triggers (validated against runtime).
        let mut trigger_names =
            self.step_load_custom_triggers(metadata, &view, Some(&library_data))?;
        // Step 2b: triggers that a provider member runs (CLOACINA-T-1292).
        trigger_names.extend(
            self.step_load_member_triggers(metadata, &view, provider_root.as_deref())
                .await?,
        );
        // Step 3: reactors → graph scheduler.
        let poll_library = self.open_poll_library(input, &view, &library_data).await?;
        self.step_load_reactors_from_library(
            metadata,
            &view,
            input.manifest,
            provider_root.as_deref(),
            poll_library.as_ref(),
        )
        .await?;
        // Step 4: trigger-less CGs — register FFI adapters for any
        // declared by the cdylib (cross-cdylib inventory doesn't
        // reach the host runtime; close that gap with FFI dispatch
        // through method index 8).
        let triggerless_graph_names = self
            .step_load_triggerless_cgs(metadata, &view, Some(&library_data))
            .await?;
        // Step 5: reactor-bound CG → graph scheduler.
        let graph_name = self
            .load_rust_reactor_bound_graph(
                input,
                &view,
                &library_data,
                poll_library,
                provider_root.as_deref(),
                &triggerless_graph_names,
            )
            .await?;
        // Step 5b: packaged `constructor!` nodes (CLOACINA-T-0832/T-0836).
        // Resolve each declared constructor node against the package's
        // BUNDLED providers and register it into the runtime registry,
        // BEFORE step 6 builds the workflow — the DAG builder
        // (`create_workflow_from_host_registry_static`) enumerates the
        // registry, so resolved nodes join the topology automatically.
        let nodes = self
            .step_load_constructor_nodes(metadata, &library_data, provider_root.clone())
            .await?;
        // Step 6: workflows (tasks + workflow + trigger-subscription
        // validation).
        let (mut task_namespaces, workflow_name, reactor_subscriptions) =
            self.step_load_workflows(metadata, &library_data).await?;
        if !nodes.is_empty() {
            task_namespaces.extend(nodes);
            self.persist_task_graph_with_nodes(metadata, &task_namespaces)
                .await;
        }

        Ok(LoadedParts {
            task_namespaces,
            workflow_name,
            builder_workflows: Vec::new(),
            trigger_names,
            graph_name,
            reactor_subscriptions,
            triggerless_graph_names,
            rust_reactor_names,
        })
    }

    /// Writes the task graph of a Rust package with constructor nodes to its
    /// row. The build wrote it without the nodes, and the scheduler reads the
    /// edges of a pinned execution from it (CLOACINA-T-1639). A failure gives a
    /// warning and does not stop the load.
    async fn persist_task_graph_with_nodes(
        &self,
        metadata: &WorkflowMetadata,
        task_namespaces: &[TaskNamespace],
    ) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let graph: Vec<(String, Vec<String>)> = task_namespaces
            .iter()
            .filter_map(|ns| {
                let task = runtime.get_task(ns)?;
                let dependencies = task.dependencies();
                Some((
                    ns.task_id.clone(),
                    dependencies.iter().map(|d| d.task_id.clone()).collect(),
                ))
            })
            .collect();
        if let Err(e) = self.registry.persist_task_graph(metadata.id, graph).await {
            warn!(
                package = %metadata.package_name,
                error = %e,
                "failed to persist the task graph of a package with constructor nodes"
            );
        }
    }

    /// Opens the library of a Rust package for its polling accumulators, when
    /// it declares one (CLOACINA-T-1378). The poll function runs in the
    /// package library. Thus the load opens the library before the reactors.
    /// Step 5 runs the graph in the same library.
    async fn open_poll_library(
        &self,
        input: &LoadInput<'_>,
        view: &PackageLoadView,
        library_data: &[u8],
    ) -> Result<
        Option<Arc<crate::computation_graph::packaging_bridge::LoadedGraphPlugin>>,
        RegistryError,
    > {
        if !crate::computation_graph::packaging_bridge::declares_polling_accumulator(
            &view.reactors,
            view.graph.as_ref(),
            &input.manifest.accumulators,
        ) {
            return Ok(None);
        }
        match crate::computation_graph::packaging_bridge::LoadedGraphPlugin::load(library_data) {
            Ok(plugin) => Ok(Some(Arc::new(plugin))),
            Err(e) => Err(self
                .refuse_graph_load(
                    input.metadata,
                    &reactor_names_of(view),
                    &format!("the library of its polling accumulators cannot be opened: {e}"),
                )
                .await),
        }
    }

    /// Step 5 of a Rust package: loads its reactor-bound graph into the graph
    /// scheduler. It runs before the workflow step, so that a workflow can
    /// find the graph by its name. When the step fails, it removes the
    /// trigger-less graphs of step 4 (CLOACINA-T-1153).
    async fn load_rust_reactor_bound_graph(
        &self,
        input: &LoadInput<'_>,
        view: &PackageLoadView,
        library_data: &[u8],
        poll_library: Option<Arc<crate::computation_graph::packaging_bridge::LoadedGraphPlugin>>,
        provider_root: Option<&std::path::Path>,
        triggerless_graph_names: &[String],
    ) -> Result<Option<String>, RegistryError> {
        let loaded = self
            .step_load_reactor_bound_cgs(
                input.metadata,
                view,
                input.manifest,
                |graph| match poll_library {
                    Some(library) => {
                        crate::computation_graph::packaging_bridge::declaration_from_plugin(
                            graph,
                            library,
                            provider_root,
                        )
                    }
                    None => crate::computation_graph::packaging_bridge::try_build_declaration_from_ffi_in(
                        graph,
                        library_data,
                        provider_root,
                    ),
                },
                provider_root,
            )
            .await;
        if loaded.is_err()
            && let Some(runtime) = &self.runtime
        {
            // CLOACINA-T-1153: a refused package leaves no trigger-less
            // graph of step 4 behind.
            for name in triggerless_graph_names {
                runtime.unregister_triggerless_graph(name);
            }
        }
        loaded
    }

    /// Loads a Python workflow package. The import runs through the
    /// `PythonRuntime` trait. Binaries that register no runtime (e.g. the
    /// compiler service) fail cleanly here; the server registers an impl at
    /// startup. The parts then go through the same step helpers as a Rust
    /// package.
    async fn load_python_workflow_parts(
        &self,
        input: &LoadInput<'_>,
        created_schedule_ids: &mut Vec<String>,
    ) -> Result<LoadedParts, RegistryError> {
        let metadata = input.metadata;
        debug!("Loading Python package: {}", metadata.package_name);
        // CLOACINA-T-0554 Phase 2: snapshot scoped runtime registries BEFORE
        // the Python import so `build_view_python` can compute the diff
        // (= primitives this package introduced) post-import.
        let (pre_reactor_names, pre_trigger_names, pre_graph_names) =
            self.snapshot_runtime_registries();
        let (loaded, cloacina_runtime, provider_root) = self.import_python_workflow(input).await?;

        // CLOACINA-T-1027: the decorators ran in the import, so the tasks
        // and their pools and requests are known now. Check before any
        // schedule is registered.
        self.check_task_placement(metadata, &loaded.task_namespaces)
            .await?;

        // build_view_python walks the scoped Runtime to produce wire-format
        // reactor/trigger/graph metadata; the step helpers consume the view
        // identically to the Rust path.
        let py_view = self.build_view_python(
            &metadata.package_name,
            &pre_reactor_names,
            &pre_trigger_names,
            &pre_graph_names,
            &input.manifest.accumulators,
        );
        // CLOACINA-T-1229: a reactor that only the import declares. The
        // package is refused.
        if let Some(reason) = self.config.no_computation_graphs.as_deref()
            && let Some(what) = declared_graph_parts(&py_view)
        {
            return Err(self.refuse_for_host(metadata, &what, reason).await);
        }
        created_schedule_ids.extend(self.step_load_cron_triggers(metadata, &py_view).await?);
        created_schedule_ids.extend(self.step_persist_poll_schedules(metadata, &py_view).await?);
        self.step_load_custom_triggers(metadata, &py_view, None)?;
        // CLOACINA-T-1631: the import put each trigger of the view into the
        // runtime, a cron trigger too. The unload takes out each one, so the
        // load of the next version sees them as new.
        let trigger_names = py_view.triggers.iter().map(|t| t.name.clone()).collect();
        // Reactors: step_load_reactors dispatches each into the scheduler
        // through the same idempotent path the Rust pipeline uses.
        self.step_load_reactors(metadata, &py_view, input.manifest, provider_root.as_deref())
            .await?;

        info!(
            "Python package loaded: {} v{} — {} tasks, workflow '{}'",
            metadata.package_name,
            metadata.version,
            loaded.task_namespaces.len(),
            loaded.workflow_name,
        );
        self.persist_python_task_graph(metadata, &loaded).await;

        // CLOACINA-T-1224: the reactor subscriptions on the workflow
        // the import registered.
        let reactor_subscriptions = cloacina_runtime
            .get_workflow(&loaded.workflow_name)
            .map(|w| w.reactor_subscriptions().to_vec())
            .unwrap_or_default();

        Ok(LoadedParts {
            task_namespaces: loaded.task_namespaces,
            workflow_name: Some(loaded.workflow_name),
            trigger_names,
            reactor_subscriptions,
            ..LoadedParts::default()
        })
    }

    /// Imports the module of a Python workflow package into the scoped
    /// runtime. Returns what the import registered, the runtime, and the
    /// staged provider root of the package.
    async fn import_python_workflow(
        &self,
        input: &LoadInput<'_>,
    ) -> Result<
        (
            crate::python_runtime::LoadedPythonWorkflow,
            Arc<Runtime>,
            Option<std::path::PathBuf>,
        ),
        RegistryError,
    > {
        let metadata = input.metadata;
        let runtime = crate::python_runtime::python_runtime().ok_or_else(|| {
            RegistryError::RegistrationFailed {
                message: "Python package {} received but no PythonRuntime is attached \
                      to this process — this binary does not support Python workflows"
                    .replace("{}", &metadata.package_name),
            }
        })?;

        let staging = input.work_dir.join("python-staging");
        let tenant_id = self.config.default_tenant_id.clone();
        let cloacina_runtime =
            self.runtime
                .clone()
                .ok_or_else(|| RegistryError::RegistrationFailed {
                    message: format!(
                        "Python package {} received but the reconciler has no Runtime attached — \
                         Python loads require a scoped Runtime",
                        metadata.package_name
                    ),
                })?;

        // CLOACINA-T-0831: stage the package's bundled constructor providers
        // BEFORE the module import — `cloaca.constructor(...)` calls resolve
        // against the provider search path DURING import. Packages that
        // bundle none stage nothing (`None`).
        let provider_root = self.stage_bundled_providers(metadata).await?;
        // CLOACINA-T-1073: the dependencies the compiler vendored for
        // this platform, when the registry holds a set for it.
        let vendored_set = self.python_vendor_set(metadata).await?;

        let archive_data = input.package_data.to_vec();
        let earlier_version = input.earlier_version;
        let import_runtime = cloacina_runtime.clone();
        let import_provider_root = provider_root.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            // CLOACINA-T-0925: `cloaca.constructor(..)` runs INSIDE the
            // module import and cannot take the directory as an argument,
            // so install it as the ambient scope for the import. The
            // Python loader carries it onto the import thread it spawns
            // (the same way it carries ScopedRuntime/ScopedRegistration).
            #[cfg(feature = "constructors-wasm")]
            let _provider_scope = crate::registry::loader::ScopedProviderSearch::for_staged_root(
                import_provider_root,
            );
            #[cfg(not(feature = "constructors-wasm"))]
            let _ = import_provider_root;
            // CLOACINA-T-1740: the files stay for the imports in the functions.
            let failed = |message| RegistryError::RegistrationFailed { message };
            let staging = runtime.package_folder().map_err(failed)?.unwrap_or(staging);
            let load = if earlier_version {
                PythonRuntime::load_earlier_workflow_package
            } else {
                PythonRuntime::load_workflow_package
            };
            load(
                runtime.as_ref(),
                &archive_data,
                vendored_set.as_deref(),
                &staging,
                &tenant_id,
                &import_runtime,
            )
            .map_err(failed)
        })
        .await
        .map_err(|e| RegistryError::RegistrationFailed {
            message: format!("spawn_blocking failed during Python load: {}", e),
        })??;
        Ok((loaded, cloacina_runtime, provider_root))
    }

    /// The Python dependencies that the compiler vendored for this platform
    /// (CLOACINA-T-1073). `None` when the registry holds no set for it.
    async fn python_vendor_set(
        &self,
        metadata: &WorkflowMetadata,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        self.registry
            .get_python_vendor(
                &metadata.package_name,
                &metadata.version,
                &cloacina_workflow_plugin::python_env::host_platform(),
            )
            .await
    }

    /// Writes the task graph of a Python package to its row (CLOACINA-T-0672).
    /// A Python package has no cdylib, so the build step writes no task list.
    /// With this list, `GET /workflows/{name}` and the UI show the tasks. A
    /// failure gives a warning and does not stop the load.
    async fn persist_python_task_graph(
        &self,
        metadata: &WorkflowMetadata,
        loaded: &crate::python_runtime::LoadedPythonWorkflow,
    ) {
        let py_task_graph: Vec<(String, Vec<String>)> = loaded
            .tasks
            .iter()
            .map(|n| (n.id.clone(), n.dependencies.clone()))
            .collect();
        if !py_task_graph.is_empty()
            && let Err(e) = self
                .registry
                .persist_task_graph(metadata.id, py_task_graph)
                .await
        {
            warn!(
                package = %metadata.package_name,
                error = %e,
                "failed to persist Python task graph metadata"
            );
        }
    }

    /// Load phase (step 7): loads the computation graph that the manifest
    /// names, when step 6 loaded no reactor-bound graph.
    ///
    /// The Rust steps load the graph of a Rust package
    /// (`step_load_reactor_bound_cgs`, CLOACINA-T-0554). This step loads only
    /// a Python graph, through the `PythonRuntime`. It puts the name of the
    /// graph and of each trigger of its module into `parts`.
    async fn load_graph_of_manifest(
        &self,
        input: &LoadInput<'_>,
        parts: &mut LoadedParts,
        created_schedule_ids: &mut Vec<String>,
    ) -> Result<(), RegistryError> {
        let manifest = input.manifest;
        if !manifest.has_computation_graph() {
            return Ok(());
        }
        if manifest.language != "python" {
            // A Rust package whose `graph_name` names a trigger-less
            // graph: step 4 loaded it, and it has no reactor-bound graph.
            debug!("No reactor-bound computation graph in a Rust package");
            return Ok(());
        }
        let (Some(graph_name), Some(entry_module)) = (&manifest.graph_name, &manifest.entry_module)
        else {
            return Err(self
                .refuse_graph_load(
                    input.metadata,
                    &[],
                    "its package.toml names a Python computation graph and no \
                     `entry_module`",
                )
                .await);
        };
        parts.trigger_names = self
            .load_python_graph(input, graph_name, entry_module, created_schedule_ids)
            .await?;
        info!(
            "Python computation graph '{}' imported from '{}'",
            graph_name, entry_module
        );
        parts.graph_name = Some(graph_name.clone());
        Ok(())
    }

    /// Loads a Python computation graph package. The import runs through the
    /// `PythonRuntime` trait. Binaries without Python support fail here
    /// instead of trying to run pyo3 they don't link.
    ///
    /// The Python view goes through the same step helpers as a Rust package
    /// (CLOACINA-T-0554). These steps run before the scheduler gets the
    /// declaration. Returns the name of each trigger that the module declares.
    async fn load_python_graph(
        &self,
        input: &LoadInput<'_>,
        graph_name: &str,
        entry_module: &str,
        created_schedule_ids: &mut Vec<String>,
    ) -> Result<Vec<String>, RegistryError> {
        let metadata = input.metadata;
        // CLOACINA-T-0554 Phase 2: pre-snapshot scoped runtime so the
        // post-load view can drive cross-package contract validation.
        let (cg_pre_reactor_names, cg_pre_trigger_names, cg_pre_graph_names) =
            self.snapshot_runtime_registries();
        let (maybe_decl, cg_provider_root) = self
            .import_python_graph(input, graph_name, entry_module)
            .await?;

        let cg_view = self.build_view_python(
            &metadata.package_name,
            &cg_pre_reactor_names,
            &cg_pre_trigger_names,
            &cg_pre_graph_names,
            &input.manifest.accumulators,
        );
        let cg_cron_ids = self.step_load_cron_triggers(metadata, &cg_view).await?;
        if !cg_cron_ids.is_empty() {
            created_schedule_ids.extend(cg_cron_ids);
        }
        created_schedule_ids.extend(self.step_persist_poll_schedules(metadata, &cg_view).await?);
        let _ = self.step_load_custom_triggers(metadata, &cg_view, None)?;
        // The graph's reactor runs with the graph's strategy
        // (CLOACINA-T-1135), named by the declaration.
        let graph_reactor = maybe_decl.as_ref().and_then(|decl| {
            decl.reactor_name
                .as_deref()
                .map(|name| (name, decl.reactor.strategy.clone()))
        });
        self.step_load_reactors_with(
            metadata,
            &cg_view,
            input.manifest,
            cg_provider_root.as_deref(),
            graph_reactor,
            None,
        )
        .await?;
        // CLOACINA-T-1153: each error of the graph load fails the
        // package load, and the version is refused with the reason.
        //
        // A Python subscriber's accumulator list is checked by the
        // scheduler, not here: the import registers no graph in the
        // Runtime, so the view has none, and `load_graph_in` runs the
        // reactor contract check against the running upstream
        // reactor. A list that differs fails it, and the version is
        // refused below (CLOACINA-T-1270).
        let cg_reactors = reactor_names_of(&cg_view);
        let Some(decl) = maybe_decl else {
            return Err(self
                .refuse_graph_load(
                    metadata,
                    &cg_reactors,
                    &format!(
                        "the import of '{entry_module}' registered no computation graph \
                         named '{graph_name}'"
                    ),
                )
                .await);
        };
        self.schedule_python_graph(
            metadata,
            graph_name,
            decl,
            cg_provider_root.as_deref(),
            &cg_reactors,
        )
        .await?;
        // The import put each trigger into the runtime, a cron trigger too;
        // the unload takes out each one, as for a workflow package.
        Ok(cg_view.triggers.into_iter().map(|t| t.name).collect())
    }

    /// Imports the module of a Python graph package. Returns the declaration
    /// of the graph and the staged provider root. The declaration has the
    /// input strategy of the manifest. It is `None` when the import
    /// registered no graph of that name.
    async fn import_python_graph(
        &self,
        input: &LoadInput<'_>,
        graph_name: &str,
        entry_module: &str,
    ) -> Result<
        (
            Option<crate::computation_graph::scheduler::ComputationGraphDeclaration>,
            Option<std::path::PathBuf>,
        ),
        RegistryError,
    > {
        let metadata = input.metadata;
        let runtime = crate::python_runtime::python_runtime().ok_or_else(|| {
            RegistryError::RegistrationFailed {
                message: format!(
                    "Python CG package {} received but no PythonRuntime \
                         is attached to this process",
                    metadata.package_name
                ),
            }
        })?;

        let staging = input.work_dir.join("python-cg-staging");
        let tenant = self.config.default_tenant_id.clone();
        let acc_overrides = input.manifest.accumulators.clone();
        let gn = graph_name.to_string();
        let em = entry_module.to_string();

        let cloacina_runtime =
            self.runtime
                .clone()
                .ok_or_else(|| RegistryError::RegistrationFailed {
                    message: format!(
                        "Python CG package {} received but the reconciler has no Runtime \
                     attached — Python loads require a scoped Runtime",
                        metadata.package_name
                    ),
                })?;
        // CLOACINA-T-0925: stage this package's own bundle and scope the
        // import to it, like the Python workflow branch. Otherwise a Python
        // CG package's provider-backed accumulators resolve against whatever
        // directory the last load left in the process global — another
        // tenant's tree in a shared server.
        let cg_provider_root = self.stage_bundled_providers(metadata).await?;
        // CLOACINA-T-1073: as the workflow branch.
        let cg_vendored_set = self.python_vendor_set(metadata).await?;
        let archive_data = input.package_data.to_vec();
        let import_runtime = cloacina_runtime.clone();
        let import_provider_root = cg_provider_root.clone();
        let mut maybe_decl = tokio::task::spawn_blocking(move || {
            #[cfg(feature = "constructors-wasm")]
            let _provider_scope = crate::registry::loader::ScopedProviderSearch::for_staged_root(
                import_provider_root,
            );
            #[cfg(not(feature = "constructors-wasm"))]
            let _ = import_provider_root;
            let failed = |message| RegistryError::RegistrationFailed { message };
            // CLOACINA-T-1740: the files stay for the imports in the functions.
            let staging = runtime.package_folder().map_err(failed)?.unwrap_or(staging);
            runtime
                .load_cg_package(
                    &archive_data,
                    cg_vendored_set.as_deref(),
                    &staging,
                    &tenant,
                    &gn,
                    &em,
                    &acc_overrides,
                    &import_runtime,
                )
                .map_err(failed)
        })
        .await
        .map_err(|e| RegistryError::RegistrationFailed {
            message: format!("spawn_blocking failed during Python CG load: {}", e),
        })??;
        // CLOACINA-T-1135: the manifest's input strategy, as the
        // compiler's describe child applies it to the document.
        if let Some(decl) = maybe_decl.as_mut() {
            crate::computation_graph::packaging_bridge::apply_manifest_input_strategy(
                decl,
                input.manifest.input_strategy.as_deref(),
            );
        }
        Ok((maybe_decl, cg_provider_root))
    }

    /// Gives the declaration of a Python graph to the graph scheduler. When
    /// the scheduler refuses it, this refuses the package with the reason
    /// (CLOACINA-T-1153).
    async fn schedule_python_graph(
        &self,
        metadata: &WorkflowMetadata,
        graph_name: &str,
        decl: crate::computation_graph::scheduler::ComputationGraphDeclaration,
        provider_root: Option<&std::path::Path>,
        cg_reactors: &[String],
    ) -> Result<(), RegistryError> {
        let loaded = {
            let scheduler_guard = self.graph_scheduler.read().await;
            match *scheduler_guard {
                Some(ref scheduler) => scheduler
                    .load_graph_in(decl, provider_root)
                    .await
                    .map(|()| true),
                None => Ok(false),
            }
        };
        match loaded {
            Ok(true) => info!(
                "Python computation graph '{}' loaded into ComputationGraphScheduler",
                graph_name
            ),
            Ok(false) => warn!(
                "Python computation graph '{}' detected but no \
                 ComputationGraphScheduler configured",
                graph_name
            ),
            Err(e) => {
                return Err(self
                    .refuse_graph_load(metadata, cg_reactors, &graph_load_reason(graph_name, &e))
                    .await);
            }
        }
        Ok(())
    }

    /// Last load phase: writes the reactor subscriptions of the workflow and
    /// records the package as loaded.
    async fn record_loaded_package(
        &self,
        metadata: &WorkflowMetadata,
        language: &str,
        parts: LoadedParts,
        pre_load_reactor_names: &std::collections::HashSet<String>,
        created_schedule_ids: &[String],
    ) -> Result<(), RegistryError> {
        // A Rust cdylib's `inventory::submit!` entries never reach the
        // host's `inventory::iter` (each packaged crate has its own
        // `cloacina-workflow-plugin` compilation), so the cross-cdylib path
        // goes through the FFI bridges (CLOACINA-T-0553 follow-ups). This
        // re-seed only catches late host-side submissions and is a no-op for
        // the typical packaged-cdylib case. Python packages register through
        // the thread-local scope and don't need it.
        if let Some(runtime) = &self.runtime
            && language == "rust"
        {
            runtime.seed_from_inventory();
        }

        // CLOACINA-T-0554 Phase 2: track reactors this package owns. Rust path
        // uses FFI metadata (cross-cdylib safe). Python path uses the
        // pre/post `Runtime::reactor_names()` diff (works because the
        // scoped Runtime is the authoritative registry for Python).
        let reactor_names: Vec<String> = if language == "rust" {
            parts.rust_reactor_names
        } else {
            self.runtime_reactor_names()
                .difference(pre_load_reactor_names)
                .cloned()
                .collect()
        };

        // CLOACINA-T-1224: the reactor subscriptions the workflow declares,
        // last, so a load that fails before here writes none.
        self.step_write_reactor_subscriptions(
            metadata,
            parts.workflow_name.as_deref(),
            &parts.reactor_subscriptions,
        )
        .await?;

        let package_state = PackageState {
            metadata: metadata.clone(),
            task_namespaces: parts.task_namespaces,
            workflow_name: parts.workflow_name,
            builder_workflows: parts.builder_workflows,
            trigger_names: parts.trigger_names,
            graph_name: parts.graph_name,
            reactor_names,
            cron_schedule_ids: created_schedule_ids.to_vec(),
            triggerless_graph_names: parts.triggerless_graph_names,
        };

        self.record_task_versions(&package_state);
        let mut loaded_packages = self.loaded_packages.write().await;
        loaded_packages.insert(metadata.id, package_state);
        drop(loaded_packages);

        Ok(())
    }

    /// Records in the runtime the package version of each task of a loaded
    /// package (CLOACINA-T-1137). The in-process executor pins an execution
    /// to that version. It fails a later task of the execution when the
    /// runtime holds a different version.
    pub(super) fn record_task_versions(&self, state: &PackageState) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        // CLOACINA-T-1230: with no package row, no version is recorded, and
        // an execution runs the loaded tasks unpinned.
        if !self.registry.keeps_package_rows() {
            return;
        }
        for ns in &state.task_namespaces {
            runtime.set_task_version(
                ns.clone(),
                crate::runtime::LoadedTaskVersion {
                    package_id: state.metadata.id,
                    version: state.metadata.version.clone(),
                },
            );
        }
    }

    /// Unloads a package from the global registries.
    ///
    /// The unload runs in the REVERSE order of the load
    /// (workflows → graphs → reactors → triggers → tasks). With this order,
    /// the bound-subscriber guard in `unload_reactor` works when an operator
    /// removes a publisher package that still has bound subscribers. The
    /// workflow and graph steps run first. The reactor step refuses if a
    /// subscriber of a different package remains, and the unload returns that refusal.
    ///
    /// Invariants: each step runs, also when an earlier step logged a
    /// failure. When the reactor step refuses, the package stays tracked
    /// with the reactors that remain loaded, so the next pass tries again
    /// (CLOACINA-T-0918).
    ///
    /// Errors: [`RegistryError::PackageNotFound`] when the reconciler does
    /// not track the package. [`RegistryError::RegistrationFailed`] when the
    /// task registrar fails. Also when a reactor of the package has bound
    /// subscribers of another package.
    ///
    /// Locking: the unload takes the `loaded_packages` and
    /// `loaded_signatures` write locks only to take the package out. After a
    /// refusal, it takes the `loaded_packages` write lock to put the rest
    /// back. The graph steps take the `graph_scheduler` read lock.
    pub(super) async fn unload_package(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<(), RegistryError> {
        debug!("Unloading package: {}", package_id);
        let package_state = self.take_package_state(package_id).await?;

        self.unload_workflow_of_package(&package_state).await;
        // CLOACINA-T-1317: reactors that run on agents were never loaded
        // into the scheduler. The host takes this package out of them.
        let hosted = self.reactor_host.is_some()
            && self.config.package_load_mode == super::PackageLoadMode::MetadataOnly;
        self.unload_graphs_of_package(&package_state, hosted).await;
        let reactors = self
            .unload_reactors_of_package(&package_state, hosted)
            .await;
        self.unload_triggers_of_package(&package_state).await;
        self.unload_tasks_of_package(&package_state, package_id)?;

        if let Some(msg) = reactors.refusal {
            self.keep_refused_reactors(package_id, &package_state, &reactors.unloaded)
                .await;
            return Err(RegistryError::RegistrationFailed { message: msg });
        }

        info!(
            "Unloaded package: {} v{}",
            package_state.metadata.package_name, package_state.metadata.version
        );

        Ok(())
    }

    /// Unload step: takes the package out of the tracked packages, and drops
    /// its signature.
    async fn take_package_state(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<PackageState, RegistryError> {
        let mut loaded_packages = self.loaded_packages.write().await;
        let package_state =
            loaded_packages
                .remove(&package_id)
                .ok_or_else(|| RegistryError::PackageNotFound {
                    package_name: package_id.to_string(),
                    version: "unknown".to_string(),
                })?;
        drop(loaded_packages);
        self.loaded_signatures.write().await.remove(&package_id);
        Ok(package_state)
    }

    /// Unload step 1: workflows.
    ///
    /// Drops the workflow registration so future executions can't kick off
    /// new runs of this package's workflow.
    async fn unload_workflow_of_package(&self, package_state: &PackageState) {
        if let Some(runtime) = &self.runtime {
            for name in &package_state.builder_workflows {
                // Another package can have the name now: the workflow of a
                // manifest takes it.
                if Self::package_has_workflow(runtime, &package_state.metadata.package_name, name) {
                    runtime.unregister_workflow(name);
                }
            }
        }
        let Some(workflow_name) = &package_state.workflow_name else {
            return;
        };
        if let Some(runtime) = &self.runtime {
            runtime.unregister_workflow(workflow_name);
        }
        // CLOACINA-T-1224: its package reactor subscriptions go at the end of
        // the pass, unless a package loaded in the pass holds the workflow.
        self.unloaded_subscription_workflows
            .lock()
            .await
            .push(workflow_name.clone());
    }

    /// Unload step 2: the graphs.
    ///
    /// First, the trigger-less graphs come out. Step 1 removed the workflow
    /// tasks that call them. Then the graph comes off its reactor. For a
    /// bundled-form graph, `unload_graph` also stops the reactor when the
    /// graph is its last subscriber. A subscriber of another package does not
    /// stop the reactor. The package of the reactor stops it in step 3.
    async fn unload_graphs_of_package(&self, package_state: &PackageState, hosted: bool) {
        if let Some(runtime) = &self.runtime {
            for name in &package_state.triggerless_graph_names {
                runtime.unregister_triggerless_graph(name);
            }
        }
        if hosted
            && (package_state.graph_name.is_some() || !package_state.reactor_names.is_empty())
            && let Some(host) = &self.reactor_host
            && let Err(e) = host
                .remove_package(
                    &self.config.default_tenant_id,
                    &package_state.metadata.package_name,
                )
                .await
        {
            warn!(
                "Failed to take package {} out of the graph runner: {}",
                package_state.metadata.package_name, e
            );
        }
        let Some(graph_name) = &package_state.graph_name else {
            return;
        };
        if let Some(runtime) = &self.runtime {
            runtime.unregister_computation_graph(graph_name);
        }
        let scheduler_guard = self.graph_scheduler.read().await;
        if !hosted
            && let Some(ref scheduler) = *scheduler_guard
            && let Err(e) = scheduler
                .unload_graph(graph_name, self.tenant_scope())
                .await
        {
            warn!("Failed to unload computation graph '{}': {}", graph_name, e);
        }
    }

    /// Unload step 3: the reactors that THIS package owns.
    ///
    /// Each reactor comes down at two layers:
    /// 1. The scheduler stops the reactor task and its accumulators, and
    ///    removes its endpoint keys. The guard in `unload_reactor` refuses
    ///    while a subscriber of another package stays bound (CLOACINA-T-0544).
    ///    The first refusal becomes the error of the unload.
    /// 2. The runtime drops the reactor constructor. Without this step, each
    ///    reload of the package keeps an old entry (CLOACINA-T-0564).
    ///
    /// Reactors blocked by bound subscribers stay registered; the next unload
    /// attempt tries again once subscribers unbind.
    async fn unload_reactors_of_package(
        &self,
        package_state: &PackageState,
        hosted: bool,
    ) -> ReactorUnload {
        let mut result = ReactorUnload::default();
        if !package_state.reactor_names.is_empty() && !hosted {
            let scheduler_guard = self.graph_scheduler.read().await;
            if let Some(ref scheduler) = *scheduler_guard {
                for reactor_name in &package_state.reactor_names {
                    let outcome = scheduler
                        .unload_reactor(reactor_name, self.tenant_scope())
                        .await;
                    result.record(package_state, reactor_name, outcome);
                }
            }
        }
        if let Some(runtime) = &self.runtime {
            for reactor_name in &result.unloaded {
                runtime.unregister_reactor(reactor_name);
            }
        }
        result
    }

    /// Unload step 4: triggers.
    ///
    /// The triggers that the load tracked come out of the runtime registry.
    /// They are the custom-poll triggers, and each trigger that the import
    /// of a Python package registered (CLOACINA-T-1631). Cron schedules
    /// go back through the attached CronWorkflowRegistrar (mirroring the load
    /// step). A missing registrar here is a best-effort no-op — if it wasn't
    /// there at load time, there is nothing to deregister either.
    async fn unload_triggers_of_package(&self, package_state: &PackageState) {
        if let Some(runtime) = &self.runtime {
            for trigger_name in &package_state.trigger_names {
                runtime.unregister_trigger(trigger_name);
            }
        }
        if package_state.cron_schedule_ids.is_empty() {
            return;
        }
        let Some(registrar) = self.cron_registrar.as_ref() else {
            warn!(
                "Package {} owns {} cron schedule(s) but no registrar is attached \
                 for unload — schedules may stay live in the DB",
                package_state.metadata.package_name,
                package_state.cron_schedule_ids.len()
            );
            return;
        };
        for schedule_id in &package_state.cron_schedule_ids {
            if let Err(e) = registrar.unregister_cron_workflow(schedule_id).await {
                warn!(
                    "Failed to drop cron schedule '{}' for package {}: {}",
                    schedule_id, package_state.metadata.package_name, e
                );
            }
        }
    }

    /// Unload step 5: tasks (drops the cdylib via the task registrar).
    ///
    /// This step always runs, so the dlopen handle gets dropped even if an
    /// earlier step warned. The task registrar drop is harmless for a
    /// reactor-only package whose unload the reactor step refused.
    fn unload_tasks_of_package(
        &self,
        package_state: &PackageState,
        package_id: WorkflowPackageId,
    ) -> Result<(), RegistryError> {
        if let Some(runtime) = &self.runtime {
            for ns in &package_state.task_namespaces {
                runtime.unregister_task(ns);
            }
        }
        let package_id_str = package_id.to_string();
        self.task_registrar
            .unregister_package_tasks(&package_id_str)
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!("Failed to unregister package tasks: {}", e),
            })
    }

    /// The rollback of a refused unload (CLOACINA-T-0918). A refused unload
    /// must keep the package tracked.
    ///
    /// The unload took the package state out first. Without a state, the next
    /// pass has nothing to unload, and the refused reactor runs with no
    /// owner. This puts back a state with only the reactors that the guard
    /// refused. The next pass then tries the unload again. The parts that the
    /// unload took down stay down.
    async fn keep_refused_reactors(
        &self,
        package_id: WorkflowPackageId,
        package_state: &PackageState,
        unloaded_reactors: &[String],
    ) {
        let remaining_reactors: Vec<String> = package_state
            .reactor_names
            .iter()
            .filter(|n| !unloaded_reactors.contains(*n))
            .cloned()
            .collect();
        let residual = PackageState {
            metadata: package_state.metadata.clone(),
            task_namespaces: Vec::new(),
            workflow_name: None,
            builder_workflows: Vec::new(),
            trigger_names: Vec::new(),
            graph_name: None,
            reactor_names: remaining_reactors,
            cron_schedule_ids: Vec::new(),
            triggerless_graph_names: Vec::new(),
        };
        let mut loaded_packages = self.loaded_packages.write().await;
        loaded_packages.insert(package_id, residual);
        drop(loaded_packages);
    }

    /// Registers the tasks of a package in the global task registry.
    pub(super) async fn register_package_tasks(
        &self,
        metadata: &WorkflowMetadata,
        package_data: &[u8],
    ) -> Result<Vec<TaskNamespace>, RegistryError> {
        debug!(
            "Loading tasks for package: {} v{}",
            metadata.package_name, metadata.version
        );

        // Extract metadata from the .so file using PackageLoader
        let package_metadata = self
            .package_loader
            .extract_metadata(package_data)
            .await
            .map_err(RegistryError::Loader)?;

        debug!(
            "Package {} contains {} tasks",
            package_metadata.package_name,
            package_metadata.tasks.len()
        );

        // Register tasks using TaskRegistrar
        let package_id = metadata.id.to_string();
        let tenant_id = Some(self.config.default_tenant_id.as_str());

        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: format!(
                    "Rust package {} received but the reconciler has no Runtime attached — \
                     Rust loads require a scoped Runtime",
                    metadata.package_name
                ),
            })?;

        let task_namespaces = self
            .task_registrar
            .register_package_tasks(
                &package_id,
                package_data,
                &package_metadata,
                tenant_id,
                runtime,
            )
            .await
            .map_err(RegistryError::Loader)?;

        info!(
            "Successfully registered {} tasks for package {} v{}",
            task_namespaces.len(),
            metadata.package_name,
            metadata.version
        );

        Ok(task_namespaces)
    }

    /// Registers the workflows of a package in the global workflow registry.
    // Cognitive complexity 65 (limit 25), 9 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn register_package_workflows(
        &self,
        metadata: &WorkflowMetadata,
        package_data: &[u8],
    ) -> Result<Option<String>, RegistryError> {
        debug!(
            "Loading workflows for package: {} v{}",
            metadata.package_name, metadata.version
        );

        // Extract metadata from the .so file using PackageLoader
        let package_metadata = self
            .package_loader
            .extract_metadata(package_data)
            .await
            .map_err(RegistryError::Loader)?;

        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: format!(
                    "Rust package {} received but the reconciler has no Runtime attached — \
                     Rust loads require a scoped Runtime",
                    metadata.package_name
                ),
            })?;

        // Check if package has tasks (which means it has a workflow since it was compiled with the macro)
        if !package_metadata.tasks.is_empty() {
            debug!(
                "Package {} has {} tasks - workflow exists since it compiled with the unified `cloacina::package!()` shell macro",
                metadata.package_name,
                package_metadata.tasks.len()
            );

            // Extract the workflow name from the package metadata.
            // The workflow name comes from the #[workflow(name = "...")] macro and
            // is now carried directly on PackageMetadata.workflow_name (sourced
            // from the cdylib's PackageTasksMetadata). Prefer it so the name we
            // register the workflow under in the runner matches exactly what the
            // API exposes and the UI executes by (CLOACINA-T-0671). Fall back to
            // the legacy template-parsing path for metadata predating the field.
            let workflow_name = if !package_metadata.workflow_name.is_empty() {
                package_metadata.workflow_name.clone()
            } else if let Some(first_task) = package_metadata.tasks.first() {
                // Legacy fallback: extract workflow name from namespaced_id_template
                let template = &first_task.namespaced_id_template;
                debug!("Parsing workflow_name from template: '{}'", template);

                // Split by "::" and extract the workflow_id part (3rd component)
                let parts: Vec<&str> = template.split("::").collect();
                if parts.len() >= 3 {
                    let workflow_part = parts[2];
                    // Handle both {workflow} placeholder and actual workflow_id
                    if workflow_part == "{workflow}" {
                        // This is a template, need to look up actual workflow_id from registered tasks
                        let mut found_id = None;
                        for namespace in runtime.task_namespaces() {
                            if namespace.package_name == metadata.package_name
                                && namespace.tenant_id == self.config.default_tenant_id
                            {
                                debug!(
                                    "Found registered task with workflow_id: '{}'",
                                    namespace.workflow_id
                                );
                                found_id = Some(namespace.workflow_id.clone());
                                break;
                            }
                        }
                        // Use found ID or fallback
                        found_id.unwrap_or_else(|| metadata.package_name.clone())
                    } else {
                        // This is the actual workflow_id
                        workflow_part.to_string()
                    }
                } else {
                    debug!("Template format unexpected, using package name as fallback");
                    metadata.package_name.clone()
                }
            } else {
                debug!("No tasks in package metadata, using package name as fallback");
                metadata.package_name.clone()
            };

            debug!(
                "Using workflow_name '{}' for workflow registration",
                workflow_name
            );

            self.register_workflow_of_package(metadata, &workflow_name)?;
            Ok(Some(workflow_name))
        } else {
            debug!(
                "Package {} has no workflow data - registering as task-only package",
                metadata.package_name
            );
            Ok(None)
        }
    }

    /// Registers the workflow `workflow_name` of a package. The runtime makes
    /// the workflow from the tasks of the package at each request. Register
    /// the tasks first.
    pub(super) fn register_workflow_of_package(
        &self,
        metadata: &WorkflowMetadata,
        workflow_name: &str,
    ) -> Result<(), RegistryError> {
        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: format!(
                    "package {} received but the reconciler has no Runtime attached",
                    metadata.package_name
                ),
            })?;
        let workflow_name = workflow_name.to_string();

        // Use the actual package name from metadata — the namespaced_id_template
        // contains unresolved placeholders like {pkg} that don't match registered tasks
        let task_package_name = metadata.package_name.clone();

        debug!(
            "Using task_package_name '{}' for task lookup",
            task_package_name
        );

        // Create the workflow directly using the runtime-scoped task registry
        // (avoid FFI isolation issues).
        let _workflow = self.create_workflow_from_host_registry(
            &task_package_name, // Use the correct package name from task metadata
            &workflow_name,
            &self.config.default_tenant_id,
        )?;

        // Register workflow constructor on the runtime so it recreates the
        // workflow from the runtime's task registry each time.
        let workflow_name_for_closure = workflow_name.clone();
        let package_name_for_closure = task_package_name.clone();
        let workflow_name_for_closure_static = workflow_name.clone();
        let tenant_id_for_closure = self.config.default_tenant_id.clone();
        let runtime_for_closure: Arc<Runtime> = runtime.clone();

        // CLOACINA-T-0924: attribute the registration to this package so a
        // SECOND package claiming the same workflow name inside the same
        // tenant is a loud load-time rejection instead of a silent
        // overwrite. (Same package re-registering still replaces — the
        // package-reload path depends on it.)
        let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
        runtime
            .try_register_workflow(&owner, workflow_name.clone(), move || {
                debug!(
                    "Creating workflow instance for {} using runtime registry",
                    workflow_name_for_closure
                );

                // Recreate the workflow from the runtime task registry each time
                match Self::create_workflow_from_host_registry_static(
                    &runtime_for_closure,
                    &package_name_for_closure,
                    &workflow_name_for_closure_static,
                    &tenant_id_for_closure,
                ) {
                    Ok(workflow) => workflow,
                    Err(e) => {
                        error!("Failed to create workflow from runtime registry: {}", e);
                        // Fallback to empty workflow
                        crate::workflow::Workflow::new(&workflow_name_for_closure)
                    }
                }
            })
            .map_err(|e| RegistryError::RegistrationFailed {
                message: e.to_string(),
            })?;

        info!(
            "Registered workflow '{}' for package {} v{}",
            workflow_name, metadata.package_name, metadata.version
        );
        Ok(())
    }

    /// Makes a workflow from the task registry of the runtime scope, so the FFI isolation does not apply.
    pub(super) fn create_workflow_from_host_registry(
        &self,
        package_name: &str,
        workflow_name: &str,
        tenant_id: &str,
    ) -> Result<crate::workflow::Workflow, RegistryError> {
        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: "create_workflow_from_host_registry called without a Runtime attached"
                    .to_string(),
            })?;
        Self::create_workflow_from_host_registry_static(
            runtime,
            package_name,
            workflow_name,
            tenant_id,
        )
    }

    /// The static form of `create_workflow_from_host_registry`, for use in closures.
    pub(super) fn create_workflow_from_host_registry_static(
        runtime: &Arc<Runtime>,
        package_name: &str,
        workflow_name: &str,
        tenant_id: &str,
    ) -> Result<crate::workflow::Workflow, RegistryError> {
        // Create workflow and add registered tasks from the runtime task registry
        let mut workflow = crate::workflow::Workflow::new(workflow_name);
        workflow.set_tenant(tenant_id);
        workflow.set_package(package_name);

        let mut found_tasks = 0;
        for namespace in runtime.task_namespaces() {
            // Only include tasks from this package, workflow, and tenant
            if namespace.package_name == package_name
                && namespace.workflow_id == workflow_name
                && namespace.tenant_id == tenant_id
            {
                let task = runtime.get_task(&namespace).ok_or_else(|| {
                    RegistryError::RegistrationFailed {
                        message: format!(
                            "Task {} vanished from runtime registry between enumeration and lookup",
                            namespace
                        ),
                    }
                })?;
                // CLOACINA-T-1045: each task of a package carries the
                // declared priority of its workflow.
                if let Some(priority) = task.placement().workflow_priority {
                    workflow.set_priority(priority);
                }
                workflow
                    .add_task(task)
                    .map_err(|e| RegistryError::RegistrationFailed {
                        message: format!(
                            "Failed to add task {} to workflow: {:?}",
                            namespace.task_id, e
                        ),
                    })?;
                found_tasks += 1;
            }
        }

        debug!(
            "Created workflow '{}' with {} tasks from runtime registry",
            workflow_name, found_tasks
        );

        // Validate and finalize the workflow
        workflow
            .validate()
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!("Workflow validation failed: {:?}", e),
            })?;

        Ok(workflow.finalize())
    }

    /// Validates that the runtime holds each trigger that `#[workflow(triggers = [...])]`
    /// names. It returns an error if a name is missing. Those triggers cannot
    /// start the workflow of the package, and the name probably has a typo.
    ///
    /// Returns the reactors that the workflow subscribes to (CLOACINA-T-1224).
    /// The load writes them as its last step.
    pub(super) async fn validate_workflow_trigger_subscriptions(
        &self,
        metadata: &WorkflowMetadata,
        package_data: &[u8],
    ) -> Result<Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>, RegistryError> {
        let package_metadata = self
            .package_loader
            .extract_metadata(package_data)
            .await
            .map_err(RegistryError::Loader)?;
        let reactor_subscriptions = package_metadata.workflow_reactor_subscriptions.clone();

        if package_metadata.workflow_triggers.is_empty() {
            return Ok(reactor_subscriptions);
        }

        let Some(runtime) = self.runtime.as_ref() else {
            warn!(
                "Package {} v{} declares workflow trigger subscriptions but the reconciler has no \
                 Runtime attached",
                metadata.package_name, metadata.version
            );
            return Ok(reactor_subscriptions);
        };

        let mut missing: Vec<String> = Vec::new();
        for trigger_name in &package_metadata.workflow_triggers {
            if runtime.get_trigger(trigger_name).is_none() {
                missing.push(trigger_name.clone());
            }
        }

        if !missing.is_empty() {
            return Err(RegistryError::RegistrationFailed {
                message: format!(
                    "Package {} v{} declares `#[workflow(triggers = [...])]` referencing \
                     trigger(s) not registered in this runtime: {:?}. Ensure the package \
                     declaring those triggers is loaded first, or remove the typo.",
                    metadata.package_name, metadata.version, missing
                ),
            });
        }

        info!(
            "Package {} v{}: validated {} workflow trigger subscription(s)",
            metadata.package_name,
            metadata.version,
            package_metadata.workflow_triggers.len()
        );
        Ok(reactor_subscriptions)
    }

    /// The last step of each load (CLOACINA-T-1224). It makes the package
    /// subscription rows of the workflow equal to the set that it declares, in
    /// the tenant of the reconciler. An empty set removes the rows of an earlier
    /// version. A condition that fails the check fails the load, and the error
    /// names the workflow. With no registrar, the step only logs a declaration.
    pub(super) async fn step_write_reactor_subscriptions(
        &self,
        metadata: &WorkflowMetadata,
        workflow_name: Option<&str>,
        declared: &[cloacina_workflow_plugin::ReactorSubscriptionDecl],
    ) -> Result<(), RegistryError> {
        let Some(workflow_name) = workflow_name else {
            if !declared.is_empty() {
                warn!(
                    "Package {} v{} declares {} reactor subscription(s) but has no workflow",
                    metadata.package_name,
                    metadata.version,
                    declared.len()
                );
            }
            return Ok(());
        };
        let Some(registrar) = self.subscription_registrar.as_ref() else {
            if !declared.is_empty() {
                warn!(
                    "Package {} v{}: workflow '{}' declares {} reactor subscription(s) but no \
                     subscription registrar is attached; they are not written",
                    metadata.package_name,
                    metadata.version,
                    workflow_name,
                    declared.len()
                );
            }
            return Ok(());
        };
        registrar
            .replace_package_subscriptions(workflow_name, &self.config.default_tenant_id, declared)
            .await
            .map_err(|e| RegistryError::RegistrationFailed {
                message: format!(
                    "Package {} v{}: the reactor subscriptions of workflow '{}' were not \
                     written: {}",
                    metadata.package_name, metadata.version, workflow_name, e
                ),
            })?;
        if !declared.is_empty() {
            info!(
                "Package {} v{}: workflow '{}' subscribes to reactor(s) {:?}",
                metadata.package_name,
                metadata.version,
                workflow_name,
                declared
                    .iter()
                    .map(|d| d.reactor.as_str())
                    .collect::<Vec<_>>()
            );
        }
        Ok(())
    }

    // ========================================================================
    // CLOACINA-T-0554 — Precedence-ordered load pipeline.
    //
    // Six steps in fixed order: cron triggers → custom triggers → reactors
    // → trigger-less CGs → reactor-bound CGs → workflows. Each helper is
    // language-agnostic: it consumes a `PackageLoadView` produced by
    // a per-language metadata-extraction adapter. Both Rust and Python
    // adapters are wired today.
    // ========================================================================

    /// Takes a snapshot of the reactor, trigger and computation graph names
    /// of the scoped Runtime. The Python load paths take it before the import.
    /// After the import registers into the same Runtime, `build_view_python`
    /// computes the difference: the primitives that this package added.
    /// With no Runtime, it returns three empty sets `(reactor, trigger, graph)`,
    /// and the callers then compute no difference.
    fn snapshot_runtime_registries(
        &self,
    ) -> (
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
    ) {
        let rt = match self.runtime.as_ref() {
            Some(rt) => rt,
            None => return Default::default(),
        };
        (
            rt.reactor_names().into_iter().collect(),
            rt.trigger_names().into_iter().collect(),
            rt.computation_graph_names().into_iter().collect(),
        )
    }

    /// Makes a `PackageLoadView` from a scoped Python Runtime and the snapshots
    /// of its reactor, trigger and graph names from before the load. The
    /// difference gives the primitives that this package added. The function
    /// walks the runtime to make wire-format metadata, in the same shape that
    /// `build_view_rust` makes from the FFI calls (CLOACINA-T-0554 Phase 2).
    pub(super) fn build_view_python(
        &self,
        package_name: &str,
        pre_reactor_names: &std::collections::HashSet<String>,
        pre_trigger_names: &std::collections::HashSet<String>,
        pre_graph_names: &std::collections::HashSet<String>,
        accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
    ) -> PackageLoadView {
        let runtime = match self.runtime.as_ref() {
            Some(rt) => rt,
            None => {
                return PackageLoadView {
                    triggers: vec![],
                    reactors: vec![],
                    graph: None,
                };
            }
        };

        // CLOACINA-T-1074: the walk of the runtime is one shared function, so
        // the compiler's describe child reads a Python package the same way.
        let view = crate::registry::package_description::python_load_view(
            runtime,
            package_name,
            pre_reactor_names,
            pre_trigger_names,
            pre_graph_names,
            accumulator_overrides,
        );
        PackageLoadView {
            triggers: view.triggers,
            reactors: view.reactors,
            graph: view.graph,
        }
    }

    /// Makes a `PackageLoadView` from a Rust cdylib, through fidius FFI.
    pub(super) async fn build_view_rust(
        &self,
        library_data: &[u8],
    ) -> Result<PackageLoadView, RegistryError> {
        let triggers = self
            .package_loader
            .extract_trigger_metadata(library_data)
            .await
            .map_err(RegistryError::Loader)
            .unwrap_or_default();

        // CLOACINA-T-1153: a library that cannot give its reactors or its
        // graph fails the load; it is not loaded without them.
        let reactors = self
            .package_loader
            .extract_reactor_metadata(library_data)
            .await
            .map_err(RegistryError::Loader)?;

        let graph = self
            .package_loader
            .extract_graph_metadata(library_data)
            .await
            .map_err(RegistryError::Loader)?;

        Ok(PackageLoadView {
            triggers,
            reactors,
            graph,
        })
    }

    /// Load step 1: cron triggers (the entries with `cron_expression.is_some()`).
    ///
    /// With an attached `CronWorkflowRegistrar`, the step makes a schedule for
    /// each cron entry. The schedule IDs go into `PackageState::cron_schedule_ids`,
    /// so the unload can delete them. With no registrar, the step logs one
    /// warning for the package and returns an empty Vec.
    // Cognitive complexity 33 (limit 25), 5 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn step_load_cron_triggers(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
    ) -> Result<Vec<String>, RegistryError> {
        let cron_entries: Vec<&cloacina_workflow_plugin::TriggerPackageMetadata> = view
            .triggers
            .iter()
            .filter(|t| t.cron_expression.is_some())
            .collect();
        if cron_entries.is_empty() {
            return Ok(Vec::new());
        }

        let Some(registrar) = self.cron_registrar.as_ref() else {
            warn!(
                "Package {} v{}: {} cron trigger(s) declared but no CronWorkflowRegistrar \
                 attached to the reconciler — cron schedules will NOT fire (this binary \
                 must wire `with_cron_registrar` to support packaged cron triggers)",
                metadata.package_name,
                metadata.version,
                cron_entries.len()
            );
            return Ok(Vec::new());
        };

        let replaced = self
            .release_trigger_names(metadata, registrar.as_ref(), &cron_entries, true)
            .await;
        let mut schedule_ids = Vec::new();
        for t in cron_entries {
            let expr = t
                .cron_expression
                .as_deref()
                .expect("cron_expression presence already filtered");
            // Register the schedule against the trigger's TARGET workflow (its
            // `#[trigger(on = "...")]` binding), NOT the trigger's own name —
            // the cron scheduler executes `workflow_name` directly. Falls back
            // to `t.name` for older package metadata that predates the
            // `workflow_name` field. (CLOACINA-T-0669)
            let target_workflow = if t.workflow_name.is_empty() {
                t.name.as_str()
            } else {
                t.workflow_name.as_str()
            };
            // The schedule runs in the trigger's own timezone
            // (`#[trigger(timezone = "...")]`, CLOACINA-T-1019). A trigger
            // that names none runs in UTC, so behavior is deterministic
            // across hosts.
            let timezone = t.timezone.as_deref().unwrap_or("UTC");
            // What the trigger declares for its schedule (CLOACINA-T-1020).
            // A value that is not a policy fails this one registration.
            let options = match crate::models::schedule::CronScheduleOptions::from_declared(
                t.catchup_policy.as_deref(),
                t.max_active_runs,
            ) {
                Ok(options) => options,
                Err(e) => {
                    warn!(
                        "Package {} v{}: cron trigger '{}' for workflow '{}' is not registered: {}",
                        metadata.package_name, metadata.version, t.name, target_workflow, e
                    );
                    continue;
                }
            };
            match registrar
                .register_cron_workflow_with_options(target_workflow, expr, timezone, &options)
                .await
            {
                Ok(id) => {
                    info!(
                        "Package {} v{}: registered cron schedule for workflow '{}' \
                         (trigger '{}', cron='{}', timezone='{}', id={})",
                        metadata.package_name,
                        metadata.version,
                        target_workflow,
                        t.name,
                        expr,
                        timezone,
                        id
                    );
                    // CLOACINA-T-1697: a row of the version before keeps its
                    // times, but the options are those of this version.
                    if replaced.contains(&id)
                        && let Err(e) = registrar.replace_cron_options(&id, &options).await
                    {
                        warn!(
                            "Package {} v{}: cron schedule {} of workflow '{}' keeps the \
                             options of the version before: {}",
                            metadata.package_name, metadata.version, id, target_workflow, e
                        );
                    }
                    // CLOACINA-T-1612: the schedule row carries the name of
                    // its trigger. A name that another schedule holds leaves
                    // the row with no name; the schedule still fires.
                    if let Err(e) = registrar.name_cron_schedule(&id, &t.name).await {
                        warn!(
                            "Package {} v{}: cron schedule {} of workflow '{}' has no \
                             trigger name: {}",
                            metadata.package_name, metadata.version, id, target_workflow, e
                        );
                    }
                    schedule_ids.push(id);
                }
                Err(e) => {
                    warn!(
                        "Package {} v{}: failed to register cron schedule for workflow '{}' \
                         (trigger '{}', cron='{}', timezone='{}'): {}",
                        metadata.package_name,
                        metadata.version,
                        target_workflow,
                        t.name,
                        expr,
                        timezone,
                        e
                    );
                }
            }
        }
        Ok(schedule_ids)
    }

    /// Makes the names of `entries` free, when a schedule of a version that
    /// this pass replaces holds one (CLOACINA-T-1697). Returns the ids of
    /// those schedules.
    async fn release_trigger_names(
        &self,
        metadata: &WorkflowMetadata,
        registrar: &dyn super::CronWorkflowRegistrar,
        entries: &[&cloacina_workflow_plugin::TriggerPackageMetadata],
        cron: bool,
    ) -> Vec<String> {
        let replaced = self.replaced_schedule_ids.lock().await.clone();
        if replaced.is_empty() {
            return replaced;
        }
        let names: Vec<String> = entries.iter().map(|t| t.name.clone()).collect();
        if let Err(e) = registrar
            .release_trigger_names(&replaced, &names, cron)
            .await
        {
            warn!(
                "Package {} v{}: the trigger names of the version before are not free: {}",
                metadata.package_name, metadata.version, e
            );
        }
        replaced
    }

    /// Load step 1b: stores `trigger`-type schedule rows for custom-poll
    /// (non-cron) triggers (COLLIERY-I-0123 / WS-6).
    ///
    /// `step_load_custom_triggers` registers the in-memory `Trigger` impl. But
    /// the trigger scheduler polls from `get_enabled_triggers()`, which reads
    /// the `schedules` rows. The Triggers read API lists the same rows. So this
    /// step makes the schedule row through the attached `CronWorkflowRegistrar`,
    /// as `step_load_cron_triggers` does. The IDs go into
    /// `PackageState::cron_schedule_ids`, because the unload deletes cron rows
    /// and poll rows by id. With no registrar, the step logs a warning and does nothing.
    // Cognitive complexity 26 (limit 25), 5 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn step_persist_poll_schedules(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
    ) -> Result<Vec<String>, RegistryError> {
        let poll_entries: Vec<&cloacina_workflow_plugin::TriggerPackageMetadata> = view
            .triggers
            .iter()
            .filter(|t| t.cron_expression.is_none())
            .collect();
        if poll_entries.is_empty() {
            return Ok(Vec::new());
        }

        let Some(registrar) = self.cron_registrar.as_ref() else {
            warn!(
                "Package {} v{}: {} poll trigger(s) declared but no CronWorkflowRegistrar \
                 attached — poll triggers will NOT be scheduled or appear in the Triggers view",
                metadata.package_name,
                metadata.version,
                poll_entries.len()
            );
            return Ok(Vec::new());
        };

        self.release_trigger_names(metadata, registrar.as_ref(), &poll_entries, false)
            .await;
        let mut schedule_ids = Vec::new();
        for t in poll_entries {
            // Bind the schedule to the trigger's TARGET workflow (its
            // `#[trigger(on = "...")]`), falling back to the trigger's own
            // name for older metadata — same convention as the cron path.
            let target_workflow = if t.workflow_name.is_empty() {
                t.name.as_str()
            } else {
                t.workflow_name.as_str()
            };
            let poll_ms = parse_humantime_duration(&t.poll_interval)
                .unwrap_or_else(|| std::time::Duration::from_secs(60))
                .as_millis()
                .min(i32::MAX as u128) as i32;
            match registrar
                .register_poll_trigger(&t.name, target_workflow, poll_ms, t.allow_concurrent)
                .await
            {
                Ok(id) => {
                    info!(
                        "Package {} v{}: registered poll-trigger schedule for workflow '{}' \
                         (trigger '{}', poll={}ms, id={})",
                        metadata.package_name,
                        metadata.version,
                        target_workflow,
                        t.name,
                        poll_ms,
                        id
                    );
                    schedule_ids.push(id);
                }
                Err(e) => {
                    warn!(
                        "Package {} v{}: failed to register poll-trigger schedule for '{}': {}",
                        metadata.package_name, metadata.version, t.name, e
                    );
                }
            }
        }
        Ok(schedule_ids)
    }

    /// Load step 2: custom-poll triggers (the entries with
    /// `cron_expression.is_none()`).
    ///
    /// An in-process trigger (compiled into the host binary) reaches the
    /// runtime through `seed_from_inventory` after dlopen. A trigger in a
    /// different cdylib does NOT, and packaged workflows usually have such
    /// triggers. A separately compiled cdylib has its own
    /// `cloacina-workflow-plugin` linker symbols, so the `inventory::iter` of
    /// the host never sees its submissions. So, when the caller gives
    /// `library_data`, this step opens the cdylib with fidius. It registers an
    /// `FfiTriggerImpl` adapter for each custom-poll trigger that is not in the
    /// runtime. The adapter calls `poll()` through method index 6
    /// (`invoke_trigger_poll`) on the plugin of the cdylib.
    // Cognitive complexity 34 (limit 25), 6 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) fn step_load_custom_triggers(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        library_data: Option<&[u8]>,
    ) -> Result<Vec<String>, RegistryError> {
        // CLOACINA-T-1292: a trigger that a provider member runs loads in
        // `step_load_member_triggers`, not through the cdylib.
        let custom: Vec<&cloacina_workflow_plugin::TriggerPackageMetadata> = view
            .triggers
            .iter()
            .filter(|t| t.cron_expression.is_none() && t.member.is_none())
            .collect();
        if custom.is_empty() {
            return Ok(Vec::new());
        }
        let Some(runtime) = self.runtime.as_ref() else {
            warn!(
                "Package {} v{}: {} custom trigger(s) declared but no Runtime is attached",
                metadata.package_name,
                metadata.version,
                custom.len()
            );
            return Ok(Vec::new());
        };
        // FFI registration path: when the cdylib bytes are available,
        // build a shared fidius PluginHandle once and register an
        // FfiTriggerImpl per custom-poll trigger that isn't already in
        // the runtime. We share the handle across all triggers from
        // this package so we only pay the dlopen cost once.
        let ffi_plugin: Option<Arc<fidius_host::PluginHandle>> = if let Some(bytes) = library_data {
            let needs_ffi = custom
                .iter()
                .any(|t| runtime.get_trigger(&t.name).is_none());
            if needs_ffi {
                match load_plugin_handle_from_bytes(bytes) {
                    Ok(h) => Some(Arc::new(h)),
                    Err(e) => {
                        warn!(
                            "Package {} v{}: failed to open cdylib for FFI trigger \
                             registration ({}); custom triggers will fall back to \
                             inventory lookup only",
                            metadata.package_name, metadata.version, e
                        );
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        // CLOACINA-T-0924: the "already in the runtime, reuse it" fast path below
        // is what lets an inventory/self-registered trigger satisfy this
        // package. Ask first whether this package is *allowed* to claim the
        // name: an entry owned by a DIFFERENT package in the same tenant is a
        // loud load-time rejection, not a silent adoption (which would also let
        // this package's unload tear down the other package's trigger).
        let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
        let mut tracked = Vec::new();
        for t in &custom {
            let free = runtime.may_claim_trigger(&owner, &t.name).map_err(|e| {
                RegistryError::RegistrationFailed {
                    message: e.to_string(),
                }
            })?;
            if !free {
                tracked.push(t.name.clone());
                continue;
            }
            if let Some(handle) = ffi_plugin.as_ref() {
                let poll_interval = parse_humantime_duration(&t.poll_interval)
                    .unwrap_or_else(|| std::time::Duration::from_secs(60));
                let handle_for_ctor = handle.clone();
                let trigger_name = t.name.clone();
                let allow_concurrent = t.allow_concurrent;
                let cron_expression = t.cron_expression.clone();
                let poll_timeout = crate::trigger::declared_poll_timeout(t);
                runtime
                    .try_register_trigger(&owner, t.name.clone(), move || {
                        std::sync::Arc::new(
                            crate::registry::loader::ffi_trigger::FfiTriggerImpl::new(
                                handle_for_ctor.clone(),
                                trigger_name.clone(),
                                poll_interval,
                                allow_concurrent,
                                cron_expression.clone(),
                            )
                            .with_poll_timeout(poll_timeout),
                        ) as std::sync::Arc<dyn cloacina_workflow::Trigger>
                    })
                    .map_err(|e| RegistryError::RegistrationFailed {
                        message: e.to_string(),
                    })?;
                info!(
                    "Package {} v{}: registered FFI trigger adapter for '{}' (poll={:?})",
                    metadata.package_name, metadata.version, t.name, poll_interval
                );
                tracked.push(t.name.clone());
            } else {
                warn!(
                    "Package {} v{}: trigger '{}' declared in metadata but no Trigger impl in runtime",
                    metadata.package_name, metadata.version, t.name,
                );
            }
        }
        Ok(tracked)
    }

    /// Load step 2b (CLOACINA-T-1292): the triggers of the package that a
    /// provider member runs. Each trigger loads from the staged providers of
    /// the package on a blocking thread. It registers into the runtime under
    /// its declared name. A trigger that cannot load fails the package load.
    pub(super) async fn step_load_member_triggers(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        provider_root: Option<&std::path::Path>,
    ) -> Result<Vec<String>, RegistryError> {
        let members: Vec<cloacina_workflow_plugin::TriggerPackageMetadata> = view
            .triggers
            .iter()
            .filter(|t| t.member.is_some())
            .cloned()
            .collect();
        if members.is_empty() {
            return Ok(Vec::new());
        }

        #[cfg(not(feature = "constructors-wasm"))]
        {
            let _ = provider_root;
            return Err(RegistryError::RegistrationFailed {
                message: format!(
                    "package {} v{} declares {} trigger(s) from a provider member, but this \
                     host was built without the `constructors-wasm` feature",
                    metadata.package_name,
                    metadata.version,
                    members.len()
                ),
            });
        }

        #[cfg(feature = "constructors-wasm")]
        {
            let Some(root) = provider_root else {
                return Err(RegistryError::RegistrationFailed {
                    message: format!(
                        "package {} v{} declares {} trigger(s) from a provider member but has \
                         no bundled providers",
                        metadata.package_name,
                        metadata.version,
                        members.len()
                    ),
                });
            };
            let Some(runtime) = self.runtime.as_ref() else {
                warn!(
                    "Package {} v{}: {} member trigger(s) declared but no Runtime is attached",
                    metadata.package_name,
                    metadata.version,
                    members.len()
                );
                return Ok(Vec::new());
            };
            let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
            let mut tracked = Vec::new();
            for t in members {
                let free = runtime.may_claim_trigger(&owner, &t.name).map_err(|e| {
                    RegistryError::RegistrationFailed {
                        message: e.to_string(),
                    }
                })?;
                if !free {
                    tracked.push(t.name.clone());
                    continue;
                }
                let root = root.to_path_buf();
                let name = t.name.clone();
                let trigger = tokio::task::spawn_blocking(move || {
                    crate::registry::loader::load_packaged_member_trigger_in(&root, &t)
                })
                .await
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!("trigger '{name}': load join: {e}"),
                })?
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!(
                        "package {} v{}: trigger '{name}': {e}",
                        metadata.package_name, metadata.version
                    ),
                })?;
                runtime
                    .try_register_trigger(&owner, name.clone(), move || trigger.clone())
                    .map_err(|e| RegistryError::RegistrationFailed {
                        message: e.to_string(),
                    })?;
                info!(
                    "Package {} v{}: registered provider member trigger '{}'",
                    metadata.package_name, metadata.version, name
                );
                tracked.push(name);
            }
            Ok(tracked)
        }
    }

    /// Load step 3: reactors. Sends each reactor entry to the graph scheduler
    /// through `dispatch_package_reactors_into_scheduler_in`.
    pub(super) async fn step_load_reactors(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
        // CLOACINA-T-0925: where THIS package's bundled providers were staged. The
        // reactor's constructor ref and its provider-backed stream accumulators
        // resolve there — never against process-wide state another tenant shares.
        provider_root: Option<&std::path::Path>,
    ) -> Result<(), RegistryError> {
        self.step_load_reactors_from_library(metadata, view, manifest, provider_root, None)
            .await
    }

    /// [`Self::step_load_reactors`] for a Rust package with a loaded library
    /// (CLOACINA-T-1378). A polling accumulator of a reactor runs its poll
    /// function in `library`.
    pub(super) async fn step_load_reactors_from_library(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
        provider_root: Option<&std::path::Path>,
        library: Option<&Arc<crate::computation_graph::packaging_bridge::LoadedGraphPlugin>>,
    ) -> Result<(), RegistryError> {
        // CLOACINA-T-1135: the reactor of this package that its graph binds
        // to runs with the graph's input strategy (the manifest's, else the
        // graph's own), on every load path. A reactor of another package keeps
        // its own; a graph that differs from it fails its load.
        let graph_reactor = view.graph.as_ref().and_then(|graph| {
            let name = graph.trigger_reactor.as_deref()?;
            let strategy = manifest
                .input_strategy
                .as_deref()
                .unwrap_or(&graph.input_strategy);
            Some((
                name,
                crate::computation_graph::packaging_bridge::input_strategy_named(strategy),
            ))
        });
        self.step_load_reactors_with(
            metadata,
            view,
            manifest,
            provider_root,
            graph_reactor,
            library,
        )
        .await
    }

    /// [`Self::step_load_reactors`], with two values from the caller: the
    /// reactor that the graph of the package binds to, and the input strategy
    /// of the graph. The in-process Python load takes them from the graph
    /// declaration of its import (CLOACINA-T-1135).
    pub(super) async fn step_load_reactors_with(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
        provider_root: Option<&std::path::Path>,
        graph_reactor: Option<(&str, crate::reactor::runtime::InputStrategy)>,
        library: Option<&Arc<crate::computation_graph::packaging_bridge::LoadedGraphPlugin>>,
    ) -> Result<(), RegistryError> {
        if view.reactors.is_empty() {
            return Ok(());
        }
        let dispatched = {
            let scheduler_guard = self.graph_scheduler.read().await;
            let Some(scheduler) = scheduler_guard.as_ref() else {
                warn!(
                    "Package {} v{}: {} reactor(s) declared but no ComputationGraphScheduler is configured",
                    metadata.package_name,
                    metadata.version,
                    view.reactors.len()
                );
                return Ok(());
            };
            crate::computation_graph::packaging_bridge::dispatch_package_reactors_from_library(
                &view.reactors,
                scheduler,
                &manifest.accumulators,
                Some(self.config.default_tenant_id.clone()),
                provider_root,
                graph_reactor,
                library,
            )
            .await
        };
        // CLOACINA-T-1153: a reactor that cannot load fails the package load.
        if let Err(e) = dispatched {
            return Err(self
                .refuse_graph_load(
                    metadata,
                    &reactor_names_of(view),
                    &format!("its reactors cannot be loaded: {e}"),
                )
                .await);
        }
        Ok(())
    }

    /// Load step 4: trigger-less graphs.
    ///
    /// An in-process trigger-less graph (compiled into the host binary)
    /// reaches the runtime through `seed_from_inventory` after dlopen.
    /// A trigger-less graph in a different cdylib does NOT, for the same
    /// linker-section reason as triggers (CLOACINA-T-0553). When the caller gives
    /// `library_data`, this step calls `get_triggerless_graph_metadata` (FFI
    /// method index 7). For each entry that is not in the runtime, it
    /// registers a `TriggerlessGraphRegistration`. Its `graph_fn` calls
    /// `invoke_triggerless_graph` (FFI method index 8). The step returns each
    /// registered name, so the unload can remove them.
    pub(super) async fn step_load_triggerless_cgs(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        library_data: Option<&[u8]>,
    ) -> Result<Vec<String>, RegistryError> {
        let Some(bytes) = library_data else {
            return Ok(Vec::new());
        };
        let Some(runtime) = self.runtime.as_ref() else {
            return Ok(Vec::new());
        };

        // CLOACINA-T-1153: an error of the read or of the open of the library
        // fails the package load. A library that does not implement the call
        // has no trigger-less graph.
        let triggerless_meta = match self
            .package_loader
            .extract_triggerless_graph_metadata(bytes)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                return Err(self
                    .refuse_graph_load(
                        metadata,
                        &reactor_names_of(view),
                        &format!("its trigger-less computation graphs cannot be read: {e}"),
                    )
                    .await);
            }
        };
        if triggerless_meta.is_empty() {
            return Ok(Vec::new());
        }

        let needs_handle = triggerless_meta
            .iter()
            .any(|m| runtime.get_triggerless_graph(&m.name).is_none());
        let plugin_handle: Option<Arc<fidius_host::PluginHandle>> = if needs_handle {
            match load_plugin_handle_from_bytes(bytes) {
                Ok(h) => Some(Arc::new(h)),
                Err(e) => {
                    return Err(self
                        .refuse_graph_load(
                            metadata,
                            &reactor_names_of(view),
                            &format!(
                                "the library of its trigger-less computation graphs cannot be \
                                 opened: {e}"
                            ),
                        )
                        .await);
                }
            }
        } else {
            None
        };

        // CLOACINA-T-0924: same claim check as custom triggers — reuse an entry
        // this package may own, reject one a different package holds.
        let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
        let mut registered = Vec::new();
        let mut newly_registered: Vec<String> = Vec::new();
        for entry in triggerless_meta {
            let free = match runtime.may_claim_triggerless_graph(&owner, &entry.name) {
                Ok(free) => free,
                Err(e) => {
                    for name in &newly_registered {
                        runtime.unregister_triggerless_graph(name);
                    }
                    return Err(self
                        .refuse_graph_load(
                            metadata,
                            &reactor_names_of(view),
                            &format!(
                                "its trigger-less computation graph '{}' cannot be \
                                 registered: {e}",
                                entry.name
                            ),
                        )
                        .await);
                }
            };
            if !free {
                registered.push(entry.name.clone());
                continue;
            }
            let Some(handle) = plugin_handle.as_ref() else {
                // The library was not opened because every graph of this name
                // is already in the runtime (linked into the host): the name
                // resolves there.
                warn!(
                    "Package {} v{}: trigger-less graph '{}' declared in metadata but \
                     no PluginHandle available for FFI dispatch",
                    metadata.package_name, metadata.version, entry.name,
                );
                continue;
            };
            let graph_fn =
                crate::registry::loader::ffi_triggerless_graph::build_ffi_triggerless_graph_fn(
                    handle.clone(),
                    entry.name.clone(),
                    entry.terminal_node_names.len(),
                );
            let name_for_ctor = entry.name.clone();
            let terminal_names = entry.terminal_node_names.clone();
            if let Err(e) =
                runtime.try_register_triggerless_graph(&owner, entry.name.clone(), move || {
                    cloacina_workflow_plugin::TriggerlessGraphRegistration {
                        name: name_for_ctor.clone(),
                        graph_fn: graph_fn.clone(),
                        terminal_node_names: terminal_names.clone(),
                    }
                })
            {
                for name in &newly_registered {
                    runtime.unregister_triggerless_graph(name);
                }
                return Err(self
                    .refuse_graph_load(
                        metadata,
                        &reactor_names_of(view),
                        &format!(
                            "its trigger-less computation graph '{}' cannot be registered: {e}",
                            entry.name
                        ),
                    )
                    .await);
            }
            info!(
                "Package {} v{}: registered FFI trigger-less graph '{}' (terminals={:?})",
                metadata.package_name, metadata.version, entry.name, entry.terminal_node_names,
            );
            newly_registered.push(entry.name.clone());
            registered.push(entry.name);
        }
        Ok(registered)
    }

    /// Load step 5: reactor-bound graphs. Sends the one computation graph of
    /// `view.graph` to the scheduler. It merges the accumulator config
    /// overrides of the manifest into the graph.
    // Cognitive complexity 35 (limit 25), 14 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn step_load_reactor_bound_cgs(
        &self,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
        // Builds the graph's declaration from its metadata, with the
        // manifest applied: a package load opens the package's library for
        // the graph function.
        build: impl FnOnce(
            &cloacina_workflow_plugin::GraphPackageMetadata,
        ) -> Result<
            crate::computation_graph::scheduler::ComputationGraphDeclaration,
            String,
        >,
        // CLOACINA-T-0925: this package's staged provider tree (see
        // `step_load_reactors`).
        provider_root: Option<&std::path::Path>,
    ) -> Result<Option<String>, RegistryError> {
        let Some(graph_meta) = view.graph.clone() else {
            return Ok(None);
        };
        info!(
            "Computation graph detected: {} (accumulators: {:?})",
            graph_meta.graph_name,
            graph_meta
                .accumulators
                .iter()
                .map(|a| &a.name)
                .collect::<Vec<_>>()
        );
        // Merge manifest accumulator configs into FFI defaults.
        let mut graph_meta = graph_meta;
        for manifest_acc in &manifest.accumulators {
            if let Some(ffi_acc) = graph_meta
                .accumulators
                .iter_mut()
                .find(|a| a.name == manifest_acc.name)
            {
                ffi_acc.accumulator_type = manifest_acc.accumulator_type.clone();
                ffi_acc.config = manifest_acc.config.clone();
            }
        }
        // CLOACINA-T-0918: honor the manifest's `[metadata] input_strategy`.
        // The `package!()` FFI shell can't see package.toml at metadata
        // time (and the Rust authoring surface has no per-graph strategy),
        // so it always reports the wire default ("latest"). The manifest is
        // authoritative here — without this override a declared
        // `input_strategy = "sequential"` was silently ignored.
        if let Some(strategy) = &manifest.input_strategy {
            graph_meta.input_strategy = strategy.clone();
        }
        // CLOACINA-T-1235: an unknown accumulator type refuses the package,
        // in place of a passthrough accumulator.
        for acc in &graph_meta.accumulators {
            if let Err(reason) = crate::computation_graph::packaging_bridge::check_accumulator_type(
                &acc.name,
                &acc.accumulator_type,
            ) {
                return Err(self
                    .refuse_graph_load(
                        metadata,
                        &reactor_names_of(view),
                        &format!("computation graph '{}': {reason}", graph_meta.graph_name),
                    )
                    .await);
            }
        }

        let scheduler_guard = self.graph_scheduler.read().await;
        let Some(scheduler) = scheduler_guard.as_ref() else {
            warn!(
                "Computation graph '{}' detected but no ComputationGraphScheduler configured",
                graph_meta.graph_name
            );
            return Ok(Some(graph_meta.graph_name));
        };

        // CLOACINA-T-0554 Phase 2: cross-package contract validation. When the
        // subscriber binds to a reactor it does not own (publisher loaded
        // by a previous package), validate the subscriber's declared
        // accumulator names match the upstream reactor's contract before
        // we hand the declaration to the scheduler. The error path here
        // names the offending package + the missing accumulators, which
        // is more actionable than the generic "different contract"
        // message that surfaces from `load_reactor`'s idempotent guard.
        if let Some(upstream_reactor_name) = graph_meta.trigger_reactor.as_deref() {
            let publisher_in_same_package = view
                .reactors
                .iter()
                .any(|r| r.name == upstream_reactor_name);
            if !publisher_in_same_package {
                if let Some(upstream_acc_names) = scheduler
                    .reactor_accumulator_names(upstream_reactor_name, self.tenant_scope())
                    .await
                {
                    let upstream_set: std::collections::HashSet<&str> =
                        upstream_acc_names.iter().map(|s| s.as_str()).collect();
                    let missing: Vec<String> = graph_meta
                        .accumulators
                        .iter()
                        .filter(|a| !upstream_set.contains(a.name.as_str()))
                        .map(|a| a.name.clone())
                        .collect();
                    if !missing.is_empty() {
                        // CLOACINA-T-1262: a later pass cannot clear this, so
                        // the version is refused, not tried again.
                        drop(scheduler_guard);
                        return Err(self
                            .refuse_graph_load(
                                metadata,
                                &reactor_names_of(view),
                                &outside_contract_reason(
                                    &graph_meta.graph_name,
                                    upstream_reactor_name,
                                    &missing,
                                    &upstream_acc_names,
                                ),
                            )
                            .await);
                    }
                } else {
                    // A publisher not loaded yet can load on a later pass:
                    // the load fails and is tried again (CLOACINA-T-1262).
                    return Err(RegistryError::RegistrationFailed {
                        message: format!(
                            "package '{}' subscribes to reactor '{}' but no such reactor is loaded; \
                             the publishing package must load before its subscribers",
                            metadata.package_name, upstream_reactor_name,
                        ),
                    });
                }
            }
        }

        // CLOACINA-T-1153: a graph library that cannot be opened fails the
        // load, in place of a graph that fails each firing.
        let mut decl = match build(&graph_meta) {
            Ok(decl) => decl,
            Err(reason) => {
                drop(scheduler_guard);
                return Err(self
                    .refuse_graph_load(metadata, &reactor_names_of(view), &reason)
                    .await);
            }
        };
        decl.tenant_id = Some(self.config.default_tenant_id.clone());

        // Mirror the CG into the scoped Runtime so executors can look it
        // up without going through the global registry.
        if let Some(runtime) = &self.runtime {
            let graph_fn = decl.reactor.graph_fn.clone();
            let accumulator_names: Vec<String> =
                decl.accumulators.iter().map(|a| a.name.clone()).collect();
            let reaction_mode = graph_meta.reaction_mode.clone();
            // CLOACINA-T-0924: attributed so a second package claiming this graph
            // name inside the same tenant is rejected loudly.
            let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
            runtime
                .try_register_computation_graph(&owner, graph_meta.graph_name.clone(), move || {
                    crate::ComputationGraphRegistration {
                        graph_fn: graph_fn.clone(),
                        trigger_reactor: None,
                        accumulator_names: accumulator_names.clone(),
                        reaction_mode: reaction_mode.clone(),
                    }
                })
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: e.to_string(),
                })?;
        }

        if let Err(e) = scheduler.load_graph_in(decl, provider_root).await {
            // CLOACINA-T-1135, CLOACINA-T-1153: a graph that does not load
            // fails the package load, and is not left in the runtime.
            drop(scheduler_guard);
            if let Some(runtime) = &self.runtime {
                runtime.unregister_computation_graph(&graph_meta.graph_name);
            }
            return Err(self
                .refuse_graph_load(
                    metadata,
                    &reactor_names_of(view),
                    &graph_load_reason(&graph_meta.graph_name, &e),
                )
                .await);
        }
        info!(
            "Computation graph '{}' loaded into ComputationGraphScheduler",
            graph_meta.graph_name
        );

        Ok(Some(graph_meta.graph_name))
    }

    /// Stages the constructor providers in a package (CLOACINA-T-0836/T-0831).
    /// It gets the `package_providers` rows and unpacks each archive into a new
    /// `providers/` tree. Returns the staged root, or `None` when the package
    /// holds no providers.
    ///
    /// BOTH load paths use it. The Rust branch calls it in Step 0/5b, before it
    /// resolves the FFI constructor declarations. The Python branch calls it
    /// BEFORE the module import, so `cloaca.constructor(...)` calls resolve
    /// against the staged providers during the load.
    ///
    /// CLOACINA-T-0925: the staging does NOT point a process-global search path at
    /// the result. The tenant is the isolation boundary, and the reconciler of
    /// each tenant runs its own loop in this process at the same time. A shared
    /// directory let one tenant see the staged providers of a different tenant,
    /// and overwrite them in a race.
    ///
    /// Now the caller owns the root. It gives the root to each host-side
    /// resolution site as an argument. Around the module import, it installs the
    /// root as a [`crate::registry::loader::ScopedProviderSearch`]. That is for
    /// the call sites (Python's `cloaca.constructor`) that cannot take it as an argument.
    ///
    /// The unpacked directory must stay while the process uses the search path,
    /// because each node load reads the wasm components again. So the function
    /// keeps the directory on purpose: one small directory for each loaded
    /// package version. Nothing in the process removes it.
    ///
    /// The function fails closed. A host built without `constructors-wasm`
    /// cannot resolve the providers of a package. For such a package, the
    /// function returns an error, and not a failure later at import or execute.
    pub(super) async fn stage_bundled_providers(
        &self,
        metadata: &WorkflowMetadata,
    ) -> Result<Option<std::path::PathBuf>, RegistryError> {
        let providers = self
            .registry
            .get_package_providers(&metadata.package_name, &metadata.version)
            .await?;
        if providers.is_empty() {
            // Hermeticity: a package that bundles NOTHING must not resolve its
            // constructor refs against whatever bundle another load staged. The
            // `None` root becomes a `ProviderScope::Unbundled` at the call site,
            // which skips the process-wide override for THIS load only (the
            // pre-T-0925 code cleared that override process-wide, which fixed the
            // load-order dependence but stomped every other tenant in flight).
            // Already-loaded nodes are unaffected — they hold their wasm handles.
            return Ok(None);
        }

        #[cfg(not(feature = "constructors-wasm"))]
        {
            Err(RegistryError::RegistrationFailed {
                message: format!(
                    "package {} v{} bundles {} constructor provider(s), but this host was \
                     built without the `constructors-wasm` feature — it cannot resolve WASM \
                     constructor providers (fail closed)",
                    metadata.package_name,
                    metadata.version,
                    providers.len()
                ),
            })
        }

        #[cfg(feature = "constructors-wasm")]
        {
            use crate::registry::loader::unpack_provider_archive;

            let providers_root = tempfile::TempDir::new()
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!("create providers dir: {e}"),
                })?
                .keep();
            for (provider_name, archive_bytes) in &providers {
                let archive_path = providers_root.join(format!("{provider_name}.cloacina"));
                std::fs::write(&archive_path, archive_bytes).map_err(|e| {
                    RegistryError::RegistrationFailed {
                        message: format!("stage provider archive '{provider_name}': {e}"),
                    }
                })?;
                unpack_provider_archive(&archive_path, &providers_root, &[]).map_err(|e| {
                    RegistryError::RegistrationFailed {
                        message: format!("unpack bundled provider '{provider_name}': {e}"),
                    }
                })?;
            }
            info!(
                "Unpacked {} bundled provider(s) for {} v{} into {}",
                providers.len(),
                metadata.package_name,
                metadata.version,
                providers_root.display()
            );
            Ok(Some(providers_root))
        }
    }

    /// Load step 5b (CLOACINA-T-0832/T-0836): resolves the packaged `constructor!`
    /// nodes against the providers in the package. It registers each node as a
    /// task in the runtime registry. So step 6 puts them in the DAG as it puts
    /// each other task.
    ///
    /// The flow:
    /// 1. It reads the `ConstructorPackageMetadata` declarations of the cdylib
    ///    (FFI method 10). A package with no constructor costs one FFI call.
    /// 2. If declarations exist, it uses the providers that
    ///    [`Self::stage_bundled_providers`] staged. When the caller gives no
    ///    root, it stages them itself.
    /// 3. It resolves each declaration with `load_constructor_node_in`, with the
    ///    member select in the configure payload and the capability grants of the tenant.
    /// 4. It registers the node under `TaskNamespace(tenant, package, workflow, id)`.
    ///
    /// It fails closed: a package that declares constructor nodes and holds no
    /// providers does not load. A member, a grant or a config that does not
    /// resolve also stops the load.
    ///
    /// `provider_root` is the tree where [`Self::stage_bundled_providers`]
    /// staged the providers of this package (`None` = it holds none). Each node
    /// resolves against THAT directory explicitly (CLOACINA-T-0925). The resolution
    /// runs on a `spawn_blocking` thread. A read of a process-global there
    /// would race with the loads of the other tenants.
    ///
    /// Returns the namespaces of the nodes. They are tasks of the package: the
    /// unload removes them, and an execution pins their version.
    pub(super) async fn step_load_constructor_nodes(
        &self,
        metadata: &WorkflowMetadata,
        library_data: &[u8],
        provider_root: Option<std::path::PathBuf>,
    ) -> Result<Vec<TaskNamespace>, RegistryError> {
        let declarations = self
            .package_loader
            .extract_constructor_metadata(library_data)
            .await
            .map_err(RegistryError::Loader)?;
        if declarations.is_empty() {
            return Ok(Vec::new());
        }

        #[cfg(not(feature = "constructors-wasm"))]
        {
            let _ = provider_root;
            return Err(RegistryError::RegistrationFailed {
                message: format!(
                    "package {} v{} declares {} constructor node(s), but this host was built \
                     without the `constructors-wasm` feature — it cannot resolve WASM \
                     constructor providers (fail closed)",
                    metadata.package_name,
                    metadata.version,
                    declarations.len()
                ),
            });
        }

        #[cfg(feature = "constructors-wasm")]
        {
            use crate::registry::loader::grants::GrantSpec;
            use crate::registry::loader::load_constructor_node_in;

            // Fail closed: decls with no bundle refuse to load — the hermetic
            // guarantee. Step 0 already staged; re-stage only if the caller had
            // nothing to hand us (keeps the direct-call test seam working).
            let providers_root = match provider_root {
                Some(root) => Some(root),
                None => self.stage_bundled_providers(metadata).await?,
            };
            let Some(providers_root) = providers_root else {
                return Err(RegistryError::RegistrationFailed {
                    message: format!(
                        "package {} v{} declares {} constructor node(s) but has NO bundled \
                         providers — the build step must bundle each `from` provider \
                         (CLOACI-T-0836) before the reconciler can resolve them",
                        metadata.package_name,
                        metadata.version,
                        declarations.len()
                    ),
                });
            };

            let runtime =
                self.runtime
                    .as_ref()
                    .ok_or_else(|| RegistryError::RegistrationFailed {
                        message: format!(
                            "package {} declares constructor nodes but the reconciler has no \
                         Runtime attached",
                            metadata.package_name
                        ),
                    })?;
            let tenant = self.config.default_tenant_id.as_str();

            // Resolve + register each declared node. wasmtime compilation is
            // blocking work; hop off the async executor per node.
            let mut namespaces = Vec::with_capacity(declarations.len());
            for decl in declarations {
                let namespace =
                    TaskNamespace::new(tenant, &metadata.package_name, &decl.workflow, &decl.id);
                let dependencies: Vec<TaskNamespace> = decl
                    .dependencies
                    .iter()
                    .map(|dep| {
                        TaskNamespace::new(tenant, &metadata.package_name, &decl.workflow, dep)
                    })
                    .collect();
                let grants = GrantSpec::from_pairs(decl.grants.clone());

                let (node_id, from, constructor) =
                    (decl.id.clone(), decl.from.clone(), decl.constructor.clone());
                // Config values crossed the FFI wire JSON-encoded (bincode can't
                // carry `serde_json::Value`); parse each back before binding.
                let config: Vec<(String, serde_json::Value)> = decl
                    .config
                    .iter()
                    .map(|(k, raw)| {
                        serde_json::from_str(raw)
                            .map(|v| (k.clone(), v))
                            .map_err(|e| RegistryError::RegistrationFailed {
                                message: format!(
                                    "constructor node '{}': config value for '{}' is not \
                                     valid JSON ({raw}): {e}",
                                    decl.id, k
                                ),
                            })
                    })
                    .collect::<Result<_, _>>()?;
                let search_path = providers_root.clone();
                let node = tokio::task::spawn_blocking(move || {
                    load_constructor_node_in(
                        &search_path,
                        &node_id,
                        &from,
                        &constructor,
                        config,
                        dependencies,
                        grants,
                    )
                })
                .await
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!("constructor node '{}' load join: {e}", decl.id),
                })?
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!(
                        "resolve constructor node '{}' (from = '{}', constructor = '{}') for \
                         package {} v{}: {e}",
                        decl.id,
                        decl.from,
                        decl.constructor,
                        metadata.package_name,
                        metadata.version
                    ),
                })?;

                runtime.register_task(namespace.clone(), move || node.clone());
                info!(
                    "Registered packaged constructor node {} (from = '{}', constructor = '{}')",
                    namespace, decl.from, decl.constructor
                );
                namespaces.push(namespace);
            }

            Ok(namespaces)
        }
    }

    /// Checks where the tasks of a package want to run (CLOACINA-T-1027).
    ///
    /// It asks the registered [`TaskPlacementCheck`](crate::registry::TaskPlacementCheck)
    /// about the tasks of the package, as the runtime holds them after the task
    /// registration. The check refuses a package with a task that names an
    /// agent pool that the tenant does not have. It also refuses a task that
    /// requests more than one agent of its pool can hold. Then the load fails,
    /// and the package row gets build status `failed` with the reason. The
    /// publisher sees the reason where a failed build shows, and the reconciler
    /// does not offer the package for a load again.
    ///
    /// This function does not check a package whose tasks name no pool and
    /// request nothing. So a package from before placements loads with no check.
    pub(super) async fn check_task_placement(
        &self,
        metadata: &WorkflowMetadata,
        task_namespaces: &[TaskNamespace],
    ) -> Result<(), RegistryError> {
        let (Some(check), Some(runtime)) = (&self.placement_check, &self.runtime) else {
            return Ok(());
        };
        let tasks: Vec<crate::registry::PlacedTask> = task_namespaces
            .iter()
            .filter_map(|ns| {
                runtime
                    .get_task(ns)
                    .map(|task| crate::registry::PlacedTask {
                        task_id: ns.task_id.clone(),
                        placement: task.placement(),
                    })
            })
            .filter(|t| {
                t.placement.pool.is_some()
                    || t.placement.cpu.is_some()
                    || t.placement.memory.is_some()
            })
            .collect();
        if tasks.is_empty() {
            return Ok(());
        }
        let Err(reason) = check.check(&self.config.default_tenant_id, &tasks).await else {
            return Ok(());
        };
        let message = format!(
            "package {} v{} is refused: {}",
            metadata.package_name, metadata.version, reason
        );
        warn!("{}", message);
        match self.registry.refuse_package(metadata.id, &message).await {
            Ok(true) => {}
            Ok(false) => debug!(
                "refused package {} v{}: this registry records no build status",
                metadata.package_name, metadata.version
            ),
            Err(e) => warn!(
                "could not record the refusal of package {} v{}: {}",
                metadata.package_name, metadata.version, e
            ),
        }
        Err(RegistryError::ValidationError { reason: message })
    }

    /// Refuses a package whose computation graph does not load
    /// (CLOACINA-T-1153). The load fails, and the version row gets build
    /// status `failed` with the reason. The versions list shows it, as for a
    /// failed build. The version stays out of service.
    ///
    /// The function unloads each of `reactors` that the scheduler runs and that
    /// no loaded package of this reconciler holds. The refused load put it
    /// there, and it would run with no graph.
    pub(super) async fn refuse_graph_load(
        &self,
        metadata: &WorkflowMetadata,
        reactors: &[String],
        reason: &str,
    ) -> RegistryError {
        self.unload_reactors_of_refused_load(metadata, reactors)
            .await;
        let message = format!(
            "package {} v{} is refused: {}",
            metadata.package_name, metadata.version, reason
        );
        warn!("{}", message);
        match self.registry.refuse_package(metadata.id, &message).await {
            Ok(true) => {}
            Ok(false) => debug!(
                "refused package {} v{}: this registry records no build status",
                metadata.package_name, metadata.version
            ),
            Err(e) => warn!(
                "could not record the refusal of package {} v{}: {}",
                metadata.package_name, metadata.version, e
            ),
        }
        RegistryError::ValidationError { reason: message }
    }

    /// Unloads each of `reactors` that no loaded package holds (see
    /// [`Self::refuse_graph_load`]).
    async fn unload_reactors_of_refused_load(
        &self,
        metadata: &WorkflowMetadata,
        reactors: &[String],
    ) {
        if reactors.is_empty() {
            return;
        }
        let held: std::collections::HashSet<String> = self
            .loaded_packages
            .read()
            .await
            .values()
            .flat_map(|state| state.reactor_names.iter().cloned())
            .collect();
        let scheduler_guard = self.graph_scheduler.read().await;
        let Some(scheduler) = scheduler_guard.as_ref() else {
            return;
        };
        for name in reactors.iter().filter(|name| !held.contains(*name)) {
            match scheduler.unload_reactor(name, self.tenant_scope()).await {
                Ok(()) => {
                    if let Some(runtime) = &self.runtime {
                        runtime.unregister_reactor(name);
                    }
                }
                Err(e) if e.contains("not loaded") => {}
                Err(e) => warn!(
                    "Package {} v{} is refused; its reactor '{}' could not be unloaded: {}",
                    metadata.package_name, metadata.version, name, e
                ),
            }
        }
    }

    /// Refuses a package version that this host cannot run (CLOACINA-T-1229).
    /// The reconciler keeps the version in a set. So the next passes do not try
    /// it again, and the reconciler logs the refusal once.
    pub(super) async fn refuse_for_host(
        &self,
        metadata: &WorkflowMetadata,
        what: &str,
        reason: &str,
    ) -> RegistryError {
        self.host_refused.write().await.insert(metadata.id);
        RegistryError::ValidationError {
            reason: format!(
                "package {} v{} is refused: it {what}, and {reason}",
                metadata.package_name, metadata.version
            ),
        }
    }

    /// Load step 6: workflows. Registers the tasks and the workflow, and
    /// validates the `#[workflow(triggers = [...])]` subscriptions against the runtime.
    ///
    /// Returns the task namespaces, the workflow name and the reactors that the
    /// workflow subscribes to (CLOACINA-T-1224).
    pub(super) async fn step_load_workflows(
        &self,
        metadata: &WorkflowMetadata,
        library_data: &[u8],
    ) -> Result<
        (
            Vec<TaskNamespace>,
            Option<String>,
            Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>,
        ),
        RegistryError,
    > {
        let task_namespaces = self.register_package_tasks(metadata, library_data).await?;
        // CLOACINA-T-1027: for a Rust package this is the first moment its
        // tasks are known (after the compile). A refused package leaves no
        // task behind.
        if let Err(refused) = self.check_task_placement(metadata, &task_namespaces).await {
            if let Some(runtime) = &self.runtime {
                for ns in &task_namespaces {
                    runtime.unregister_task(ns);
                }
            }
            if let Err(e) = self
                .task_registrar
                .unregister_package_tasks(&metadata.id.to_string())
            {
                warn!("could not unregister the tasks of a refused package: {}", e);
            }
            return Err(refused);
        }
        let workflow_name = self
            .register_package_workflows(metadata, library_data)
            .await?;
        // CLOACINA-T-0554 Phase 2 e2e fix: seed inventory BEFORE the trigger
        // subscription validator runs. `register_package_tasks` above
        // dlopened the cdylib, which triggered the package's
        // `inventory::submit!` blocks. Without this seed call, the
        // submitted entries sit in inventory but aren't reflected in
        // the runtime's trigger registry yet, so a workflow that
        // declares `triggers = [...]` against a trigger from the same
        // cdylib would always fail validation. The end-of-load seed
        // call elsewhere covers re-seeds for late lookups; this one
        // makes the in-package case work.
        if let Some(runtime) = &self.runtime {
            runtime.seed_from_inventory();
        }
        let reactor_subscriptions = self
            .validate_workflow_trigger_subscriptions(metadata, library_data)
            .await?;
        Ok((task_namespaces, workflow_name, reactor_subscriptions))
    }
}

/// CLOACINA-T-0554: one package metadata view, the input of the ordered load steps.
/// It holds wire-format types from `cloacina-workflow-plugin`. The Rust FFI
/// path (`build_view_rust`) and the Python Runtime path (`build_view_python`)
/// both make values of this shape.
pub(super) struct PackageLoadView {
    pub(super) triggers: Vec<cloacina_workflow_plugin::TriggerPackageMetadata>,
    pub(super) reactors: Vec<cloacina_workflow_plugin::ReactorPackageMetadata>,
    pub(super) graph: Option<cloacina_workflow_plugin::GraphPackageMetadata>,
}

/// Returns the computation graph parts that a package declares, in words for
/// a refusal (CLOACINA-T-1229): its graph, or else its reactors. Returns `None`
/// when it declares neither.
fn declared_graph_parts(view: &PackageLoadView) -> Option<String> {
    if let Some(graph) = &view.graph {
        return Some(format!(
            "declares the computation graph '{}'",
            graph.graph_name
        ));
    }
    let names: Vec<&str> = view.reactors.iter().map(|r| r.name.as_str()).collect();
    match names.as_slice() {
        [] => None,
        [one] => Some(format!("declares the reactor '{one}'")),
        many => Some(format!("declares the reactors '{}'", many.join("', '"))),
    }
}

#[cfg(test)]
mod tests;
