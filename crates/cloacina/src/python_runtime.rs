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

//! Indirection layer between the reconciler and the Python runtime.
//!
//! Python-language workflow packages need a pyo3-backed runtime to import
//! user code and register tasks. That runtime lives behind the
//! [`PythonRuntime`] trait, so it can live in a separate crate
//! (`cloacina-python`, CLOACINA-T-0529). Binaries that do not run Python
//! (e.g. `cloacina-compiler`) do not link the implementation. So they do not
//! pull in pyo3 or `Python3.framework`.
//!
//! A process that needs Python support calls [`register_python_runtime`]
//! once at startup. The reconciler finds the registration through
//! [`python_runtime`]. If the process has no registration, Python packages
//! fail at reconcile time with a clear `not attached` error.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::computation_graph::scheduler::ComputationGraphDeclaration;
use crate::runtime::Runtime;
use crate::task::TaskNamespace;

/// One task in a loaded Python workflow, with its dependency edges
/// (CLOACINA-T-0672). The loader captures it on the host side, from the scoped
/// Runtime, before it drops that Runtime. Then the reconciler can store the
/// task DAG in the package metadata, and the UI can show it like a Rust
/// workflow.
pub struct PythonTaskNode {
    /// Local task id (e.g. `"finish"`).
    pub id: String,
    /// Local ids of the tasks this task depends on (e.g. `["prepare"]`).
    pub dependencies: Vec<String>,
}

/// Result of loading a Python workflow package.
pub struct LoadedPythonWorkflow {
    /// Tasks registered in the global task registry under their fully-qualified
    /// namespace. The reconciler tracks these so it can unregister on unload.
    pub task_namespaces: Vec<TaskNamespace>,
    /// Dependency edges of each task (local ids), to store and show the task
    /// DAG. They mirror `PackageMetadata.tasks` of the Rust path. (CLOACINA-T-0672)
    pub tasks: Vec<PythonTaskNode>,
    /// Name of the workflow registered in the global workflow registry.
    pub workflow_name: String,
}

/// Runtime that loads Python-language packages.
///
/// Implementations run on the calling thread (typically inside a
/// `spawn_blocking`). They start the Python interpreter when they need it.
/// Each error is a `String`, because the reconciler wraps it in
/// `RegistryError::RegistrationFailed` anyway.
pub trait PythonRuntime: Send + Sync {
    /// The version of the Python interpreter of this process (`"3.11.9"`).
    /// The registry checks an uploaded Python package against it
    /// (CLOACINA-T-1048). `None`: the runtime does not report one.
    fn python_version(&self) -> Option<String> {
        None
    }

    /// Makes a folder for the files of one package version, for a process that
    /// loads packages itself (CLOACINA-T-1740). Give it as `staging_dir` to the
    /// next load. The runtime removes it when nothing can run code of that
    /// version, or when the load fails.
    ///
    /// `None`, the default: the runtime makes no folder. The caller gives a
    /// folder of its own and removes it.
    ///
    /// # Errors
    /// Returns an error text when the implementation cannot make the folder.
    fn package_folder(&self) -> Result<Option<PathBuf>, String> {
        Ok(None)
    }

    /// Extracts a `.cloacina` archive and imports the entry module. Then it
    /// registers the tasks and triggers of the module in the global registries
    /// for the given tenant.
    ///
    /// `vendored_set` is the archive of the dependencies a compiler vendored
    /// for this package and this platform, when the registry holds one
    /// (CLOACINA-T-1073). The runtime unpacks it into the staged package's
    /// `vendor/<platform>/` before the import.
    ///
    /// # Errors
    /// Returns an error text when the implementation cannot extract, stage or import the
    /// package.
    fn load_workflow_package(
        &self,
        archive_data: &[u8],
        vendored_set: Option<&[u8]>,
        staging_dir: &Path,
        tenant_id: &str,
        runtime: &Arc<Runtime>,
    ) -> Result<LoadedPythonWorkflow, String>;

    /// Does the same as [`load_workflow_package`](Self::load_workflow_package)
    /// for an earlier version of a package, while another version is in
    /// service (CLOACINA-T-1639). `runtime` is a runtime of its own for the
    /// earlier version. The import must not change what the version in service
    /// sees in the interpreter.
    ///
    /// The default implementation calls `load_workflow_package`.
    ///
    /// # Errors
    /// Returns an error text when the implementation cannot extract, stage or import the
    /// package.
    fn load_earlier_workflow_package(
        &self,
        archive_data: &[u8],
        vendored_set: Option<&[u8]>,
        staging_dir: &Path,
        tenant_id: &str,
        runtime: &Arc<Runtime>,
    ) -> Result<LoadedPythonWorkflow, String> {
        self.load_workflow_package(archive_data, vendored_set, staging_dir, tenant_id, runtime)
    }

    /// Extracts a Python computation graph package and imports it. Then it
    /// builds the [`ComputationGraphDeclaration`] that the `ComputationGraphScheduler` loads.
    /// Returns `None` if the imported module registered no executor for
    /// `graph_name`. This matches the prior behavior, where the caller silently
    /// moves on.
    ///
    /// # Errors
    /// Returns an error text when the implementation cannot extract, stage or import the
    /// package, or build the declaration.
    #[allow(clippy::too_many_arguments)]
    fn load_cg_package(
        &self,
        archive_data: &[u8],
        vendored_set: Option<&[u8]>,
        staging_dir: &Path,
        tenant_id: &str,
        graph_name: &str,
        entry_module: &str,
        accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
        runtime: &Arc<Runtime>,
    ) -> Result<Option<ComputationGraphDeclaration>, String>;
}

static PYTHON_RUNTIME: OnceLock<Arc<dyn PythonRuntime>> = OnceLock::new();

/// Install a [`PythonRuntime`] implementation for this process. Only the
/// first call wins: the process ignores later calls. Processes with no
/// Python responsibility (e.g. `cloacina-compiler`) never call this. In
/// those processes, Python packages fail at reconcile time with a clear error.
pub fn register_python_runtime(runtime: Arc<dyn PythonRuntime>) {
    let _ = PYTHON_RUNTIME.set(runtime);
    init_python_runtime_health_metrics();
}

/// Fetch the registered [`PythonRuntime`], if any. Returns `None` when this
/// process has no runtime.
pub fn python_runtime() -> Option<Arc<dyn PythonRuntime>> {
    PYTHON_RUNTIME.get().cloned()
}

// ---------------------------------------------------------------------------
// Wedged-runtime health surface (CLOACINA-T-0919)
// ---------------------------------------------------------------------------
//
// CPython is a single embedded interpreter per process. If user code hangs at
// module scope during a package import AND cannot be interrupted (a C-level
// hold that never releases the GIL), the Python subsystem is disabled
// process-wide until restart — every later import blocks on a GIL that will
// never be handed back. There is no in-process recovery for that state, so the
// floor requirement is that it is LOUD: a sticky process-global flag with a
// human-readable reason, a gauge, and a readiness failure. Operators see the
// replica as unhealthy instead of watching Python packages silently stop
// loading.
//
// The flag is deliberately one-way (latching). A wedged interpreter does not
// un-wedge; anything that "succeeds" afterwards succeeded despite the wedge,
// not because it cleared.

static PYTHON_RUNTIME_WEDGED: AtomicBool = AtomicBool::new(false);
static PYTHON_RUNTIME_WEDGED_REASON: Mutex<Option<String>> = Mutex::new(None);

/// Latch the process-global flag that says the Python runtime has wedged.
///
/// `cloacina-python` calls this when it cannot interrupt an import thread
/// and must abandon it while that thread (presumably) holds the GIL. Emits
/// the `cloacina_python_runtime_wedged` gauge and an `error!` that names the
/// cause. Repeat calls keep the FIRST reason. That reason wedged the
/// interpreter; later ones are collateral.
pub fn mark_python_runtime_wedged(reason: impl Into<String>) {
    let reason = reason.into();
    let first = !PYTHON_RUNTIME_WEDGED.swap(true, Ordering::SeqCst);
    if first && let Ok(mut slot) = PYTHON_RUNTIME_WEDGED_REASON.lock() {
        *slot = Some(reason.clone());
    }
    metrics::gauge!("cloacina_python_runtime_wedged").set(1.0);
    tracing::error!(
        reason = %reason,
        first_wedge = first,
        "PYTHON RUNTIME WEDGED — the embedded interpreter is holding the GIL and \
         cannot be recovered in-process. All further Python package loads in this \
         process will hang or fail; /ready now reports not-ready. Restart the \
         process to recover, and remove/fix the offending package first."
    );
}

/// Whether the embedded Python interpreter of this process has wedged.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn is_python_runtime_wedged() -> bool {
    PYTHON_RUNTIME_WEDGED.load(Ordering::SeqCst)
}

/// Reason the Python runtime has wedged, or `None` when it is healthy (or
/// when this process does not use Python at all).
pub fn python_runtime_wedged_reason() -> Option<String> {
    if !is_python_runtime_wedged() {
        return None;
    }
    PYTHON_RUNTIME_WEDGED_REASON
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .or_else(|| Some("python runtime wedged (reason unavailable)".to_string()))
}

/// Record a successful interrupt of a hung Python import thread
/// (`PyThreadState_SetAsyncExc` landed and the thread joined). The package
/// load failed, but the interpreter stayed healthy. This is the good outcome
/// of the ladder.
pub fn record_python_import_interrupted() {
    metrics::counter!("cloacina_python_import_interrupted_total").increment(1);
}

/// Clear the wedged flag. **Test support only.**
///
/// In production the flag latches for a reason: a wedged interpreter does
/// not heal. But the flag is process-global, so a test that sets it would
/// poison every later test in the same binary. Downstream crates
/// (`cloacina-server`) need this to assert the `/ready` effect and then put
/// the process back.
#[doc(hidden)]
pub fn reset_python_runtime_wedged_for_tests() {
    PYTHON_RUNTIME_WEDGED.store(false, Ordering::SeqCst);
    if let Ok(mut slot) = PYTHON_RUNTIME_WEDGED_REASON.lock() {
        *slot = None;
    }
    metrics::gauge!("cloacina_python_runtime_wedged").set(0.0);
}

/// Publish the wedged gauge as `0` while the flag is clear, so the series
/// exists on healthy processes. Alert rules need a baseline, and they cannot
/// see a gauge that only appears on a broken process. `register_python_runtime`
/// calls this.
pub fn init_python_runtime_health_metrics() {
    if !is_python_runtime_wedged() {
        metrics::gauge!("cloacina_python_runtime_wedged").set(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests the flag: set, then read, then reason. The flag latches on the
    /// first reason. (Process-global by design; this is the only test that
    /// touches it.)
    #[test]
    fn wedged_flag_latches_first_reason() {
        reset_python_runtime_wedged_for_tests();
        assert!(!is_python_runtime_wedged());
        assert_eq!(python_runtime_wedged_reason(), None);

        mark_python_runtime_wedged("python runtime wedged by package alpha import hang");
        assert!(is_python_runtime_wedged());
        assert_eq!(
            python_runtime_wedged_reason().as_deref(),
            Some("python runtime wedged by package alpha import hang")
        );

        // A second wedge does not overwrite the original cause.
        mark_python_runtime_wedged("python runtime wedged by package beta import hang");
        assert_eq!(
            python_runtime_wedged_reason().as_deref(),
            Some("python runtime wedged by package alpha import hang")
        );

        // Leave the process healthy for anything else in this binary.
        reset_python_runtime_wedged_for_tests();
        assert!(!is_python_runtime_wedged());
    }
}
