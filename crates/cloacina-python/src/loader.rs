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

//! The loader of Python workflow packages.
//!
//! It imports a Python workflow module through PyO3, and the `@task`
//! decorators register their tasks. Then the loader collects the registered
//! tasks and builds the workflow.
//!
//! This module connects extracted `.cloacina` packages to the task execution
//! engine of Cloacina.

use pyo3::ffi::c_str;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList, PyModule};
use std::path::{Path, PathBuf};

use super::task::{pop_workflow_context, push_workflow_context};
use super::workflow_context::PyWorkflowContext;
use cloacina::runtime::Runtime;
use cloacina::task::TaskNamespace;
use std::sync::Arc;

use crate::import_guard::{ImportThreadIdent, import_timeout, supervise_import};
use crate::package_files::{PackageFiles, ScopedFiles};
use crate::registration_scope::{ImportedPackage, RegistrationScope, ScopedPackage};
use crate::runtime_scope::{ScopedRuntime, current_runtime};

/// Gives the provider scope of the CALLING thread (CLOACINA-T-0925).
///
/// The reconciler sets it around a package load. It names the staged
/// `providers/` tree for the `cloaca.constructor(from = ..)` calls of the
/// package. Imports run on a new thread, and a thread-local value stays on its
/// thread. Thus the loader copies the scope here and sets it again on the
/// import thread. `ScopedRuntime` and `ScopedRegistration` get the same
/// treatment.
fn provider_scope_of_caller() -> Option<cloacina::registry::loader::ProviderScope> {
    cloacina::registry::loader::current_provider_scope()
}

/// Sets a copied provider scope on this thread for the time of the import.
///
/// With `None` (embedded use, a direct import, tests), providers resolve on
/// the process-wide path, as before CLOACINA-T-0925.
fn enter_provider_scope(
    scope: Option<cloacina::registry::loader::ProviderScope>,
) -> cloacina::registry::loader::ScopedProviderSearch {
    cloacina::registry::loader::ScopedProviderSearch::enter_opt(scope)
}

/// The names of Python stdlib modules that an extracted package must not
/// contain. A malicious package can shadow these modules to take control of
/// the execution.
const STDLIB_DENY_LIST: &[&str] = &[
    "os",
    "sys",
    "subprocess",
    "shutil",
    "socket",
    "http",
    "urllib",
    "ctypes",
    "importlib",
    "pathlib",
    "io",
    "json",
    "pickle",
    "marshal",
    "code",
    "codeop",
    "compile",
    "compileall",
    "builtins",
    "signal",
    "multiprocessing",
    "threading",
    "tempfile",
    "glob",
    "fnmatch",
];

/// The error type of the Python package loader.
#[derive(Debug, thiserror::Error)]
pub enum PythonLoaderError {
    /// The import of the Python module failed, or a package file shadows a stdlib module.
    #[error("Python import failed: {0}")]
    ImportError(String),

    /// The check of the workflow or of its reactor subscriptions failed.
    #[error("Workflow validation failed: {0}")]
    ValidationError(String),

    /// The import registered nothing, or a registration failed.
    #[error("Task registration failed: {0}")]
    RegistrationError(String),

    /// A fault of the Python runtime, such as a Python exception, a panic or an import timeout.
    #[error("Python runtime error: {0}")]
    RuntimeError(String),
}

impl From<PyErr> for PythonLoaderError {
    fn from(err: PyErr) -> Self {
        PythonLoaderError::RuntimeError(err.to_string())
    }
}

/// Makes sure that the embedded interpreter has the `cloaca` Python module.
///
/// User workflow code does `from cloaca import task, WorkflowBuilder`. The
/// server has no `cloaca` wheel from pip. Thus, in the server, this function
/// adds a `cloaca` module to `sys.modules`. `crate::register_authoring` fills
/// it, as for the wheel.
///
/// # Errors
///
/// Returns an error when the import of `sys` fails, or when Python cannot make or add the module.
pub fn ensure_cloaca_module(py: Python) -> PyResult<()> {
    let sys_modules = py.import("sys")?.getattr("modules")?;

    // Already registered — nothing to do
    if sys_modules.contains("cloaca")? {
        return Ok(());
    }

    let module = PyModule::new(py, "cloaca")?;

    // The `cloaca` authorship contract — the single source of truth lives in
    // `crate::register_authoring` (the maturin wheel `#[pymodule]` calls the
    // exact same fn), so wheel/server symbol drift is structurally impossible
    // (COLLIERY-I-0136). Host-only symbols (runner/admin) are wheel-only by
    // design — the server IS the runner, so its `cloaca` is authorship-only.
    crate::register_authoring(&module)?;

    // Register in sys.modules so `import cloaca` works
    sys_modules.set_item("cloaca", &module)?;

    Ok(())
}

/// Checks that the extracted package directories do not shadow stdlib
/// modules.
///
/// The function reads `workflow_dir` and `vendor_dir` for `.py` files or
/// directories with the name of a known stdlib module. It gives an error if
/// it finds one.
///
/// # Errors
///
/// Returns `PythonLoaderError::ImportError` when an entry has the name of a module of the stdlib
/// deny list.
pub fn validate_no_stdlib_shadowing(
    workflow_dir: &Path,
    vendor_dir: &Path,
) -> Result<(), PythonLoaderError> {
    for dir in [workflow_dir, vendor_dir] {
        if !dir.exists() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                // Check for module.py or module/ (package directory)
                let module_name = name_str.strip_suffix(".py").unwrap_or(&name_str);
                if STDLIB_DENY_LIST.contains(&module_name) {
                    return Err(PythonLoaderError::ImportError(format!(
                        "Package contains '{}' which shadows Python stdlib module '{}' — rejected for security",
                        name_str, module_name
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Imports a Python workflow module and registers its tasks. The workflow
/// name is the package name.
///
/// This function connects extracted Python packages to the execution engine
/// of Cloacina:
///
/// 1. It makes sure that the interpreter has the `cloaca` module.
/// 2. It adds the workflow and vendor directories to `sys.path`.
/// 3. It pushes a workflow context, so that the `@task` decorators know the
///    namespace.
/// 4. It imports the entry module, and the decorators register.
/// 5. It collects the registered tasks, then builds and validates the
///    workflow.
/// 6. It gives the list of registered task namespaces.
///
/// # Arguments
///
/// * `workflow_dir` — The path of the extracted `workflow/` directory.
/// * `vendor_dir` — The path of the extracted `vendor/` directory.
/// * `entry_module` — The dotted module path (e.g., `"workflow.tasks"`).
/// * `package_name` — The package name from the manifest.
/// * `tenant_id` — The tenant of the namespace.
/// * `runtime` — The `Runtime` that gets the registrations.
///
/// # Errors
///
/// Returns the errors of [`import_and_register_python_workflow_named`].
pub fn import_and_register_python_workflow(
    workflow_dir: &Path,
    vendor_dir: &Path,
    entry_module: &str,
    package_name: &str,
    tenant_id: &str,
    runtime: Arc<Runtime>,
) -> Result<Vec<TaskNamespace>, PythonLoaderError> {
    // Default: use package_name as workflow_name
    import_and_register_python_workflow_named(
        workflow_dir,
        vendor_dir,
        entry_module,
        package_name,
        package_name,
        tenant_id,
        runtime,
    )
}

/// One import of a package at a time (CLOACINA-T-1633).
///
/// The decorators `@cloaca.trigger` and `cloaca.workflow(triggers=[...])`
/// write to lists of the whole process, and the loader clears and takes those
/// lists around the import. Each tenant of a server has a reconciler, and
/// two reconcilers can import at the same time. Python changes threads in
/// the middle of an import. Without this lock one import cleared or took
/// what the other declared. The caller of an import holds the lock from before the
/// import thread starts until the thread ends, so the wait is not part of the
/// time limit of the import. The embedded runner holds it while it takes the
/// triggers of the application.
static IMPORT_SERIAL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Takes the lock that lets one package import run at a time. See
/// [`IMPORT_SERIAL`].
pub(crate) fn one_import_at_a_time() -> parking_lot::MutexGuard<'static, ()> {
    IMPORT_SERIAL.lock()
}

/// Does the same as [`import_and_register_python_workflow`], with a given
/// `workflow_name`.
///
/// # Errors
///
/// Returns `PythonLoaderError::RuntimeError` when the interpreter has a wedge, or when the import
/// passes its deadline.
/// Returns `PythonLoaderError::ImportError` when a package file shadows a stdlib module, or when
/// the import fails.
/// Returns `PythonLoaderError::ValidationError` or `RegistrationError` when the registered tasks do
/// not make a valid workflow.
pub fn import_and_register_python_workflow_named(
    workflow_dir: &Path,
    vendor_dir: &Path,
    entry_module: &str,
    package_name: &str,
    workflow_name: &str,
    tenant_id: &str,
    runtime: Arc<Runtime>,
) -> Result<Vec<TaskNamespace>, PythonLoaderError> {
    WorkflowImport {
        workflow_dir: workflow_dir.to_path_buf(),
        vendor_dir: vendor_dir.to_path_buf(),
        entry_module: entry_module.to_string(),
        package_name: package_name.to_string(),
        workflow_name: workflow_name.to_string(),
        tenant_id: tenant_id.to_string(),
        earlier_version: false,
        files: None,
    }
    .start(runtime)
}

/// One import of a Python workflow package, on its own import thread.
pub(crate) struct WorkflowImport {
    pub(crate) workflow_dir: PathBuf,
    pub(crate) vendor_dir: PathBuf,
    pub(crate) entry_module: String,
    pub(crate) package_name: String,
    pub(crate) workflow_name: String,
    pub(crate) tenant_id: String,
    /// The import is of an earlier version, while another version of the
    /// package is in service (CLOACINA-T-1639). Its modules leave
    /// `sys.modules` and `sys.path` after the import.
    pub(crate) earlier_version: bool,
    /// The files of the package, when they stay for its functions
    /// (CLOACINA-T-1740). `None`: the files are of the caller.
    pub(crate) files: Option<Arc<PackageFiles>>,
}

impl WorkflowImport {
    /// Checks the package, then runs the import on a new thread and waits for
    /// it. The errors are those of [`import_and_register_python_workflow_named`].
    pub(crate) fn start(
        self,
        runtime: Arc<Runtime>,
    ) -> Result<Vec<TaskNamespace>, PythonLoaderError> {
        // A wedged interpreter cannot run another import — fail fast instead of
        // parking a thread on a GIL that will never be released (CLOACINA-T-0919).
        crate::import_guard::ensure_python_runtime_usable(&self.package_name)?;

        // SECURITY: Check for stdlib shadowing before importing
        validate_no_stdlib_shadowing(&self.workflow_dir, &self.vendor_dir)?;

        let timeout = import_timeout();

        // CLOACINA-T-0919: the supervisor needs the import thread's Python thread id
        // so it can inject an async exception if module-scope code never returns.
        let ident = ImportThreadIdent::new();
        let thread_ident = ident.clone();
        let supervise_label = self.package_name.clone();

        // PyO3 operations must happen on a thread that can acquire the GIL.
        // Wrap in a timeout to catch infinite loops during import.
        // CLOACINA-T-0925: the loader installs the package's provider scope on the
        // calling thread; capture it here so the import thread we are about to spawn
        // resolves `cloaca.constructor(from = ..)` against THIS package's staged
        // providers (a thread-local does not follow a thread hop).
        let provider_scope = provider_scope_of_caller();

        let _one_import = one_import_at_a_time();
        let handle = std::thread::spawn(move || self.run(runtime, provider_scope, thread_ident));

        // Wait with timeout — and, on timeout, escalate through the interrupt →
        // surface ladder instead of abandoning a GIL-holding thread (CLOACINA-T-0919).
        supervise_import(&supervise_label, handle, ident, timeout)
    }

    /// The root of the modules of the package.
    fn top_level(&self) -> &str {
        top_level_of(&self.entry_module)
    }

    /// Runs the import on the import thread.
    ///
    /// The function sets the thread-local scopes first, with no interpreter
    /// lock. Then it takes the lock for the import and the registration.
    fn run(
        self,
        runtime: Arc<Runtime>,
        provider_scope: Option<cloacina::registry::loader::ProviderScope>,
        thread_ident: Arc<ImportThreadIdent>,
    ) -> Result<Vec<TaskNamespace>, PythonLoaderError> {
        // Install the scoped runtime on this worker thread so every
        // @task/@trigger/@workflow_builder registration triggered by the
        // import below resolves it via `current_runtime()`.
        let _scope = ScopedRuntime::new(runtime).map_err(PythonLoaderError::RuntimeError)?;
        // CLOACINA-T-0921: stamp every registration this import triggers with the
        // owning tenant + package.
        let _registration = crate::registration_scope::ScopedRegistration::for_package(
            Some(self.tenant_id.as_str()),
            Some(self.package_name.as_str()),
        );
        // CLOACINA-T-1731: the owner of what a `WorkflowBuilder` registers.
        let _package = ScopedPackage::new(Some(ImportedPackage {
            tenant_id: self.tenant_id.clone(),
            package: self.package_name.clone(),
            workflow: Some(self.workflow_name.clone()),
        }));
        // CLOACINA-T-1740: the files that the registrations of this import hold.
        let _files = ScopedFiles::new(self.files.clone());
        // CLOACINA-T-0925: whose providers this import resolves against.
        let _provider_scope = enter_provider_scope(provider_scope);
        Python::attach(|py| {
            // Publish this thread's Python ident BEFORE any user code runs,
            // so a module-scope hang is interruptible (CLOACINA-T-0919).
            thread_ident.record(py);
            let in_service = if self.earlier_version {
                Some(PackageModules::of(py, self.top_level())?)
            } else {
                None
            };
            let imported = self
                .import_entry_module(py)
                .and_then(|context| self.register(&context));
            if let Some(in_service) = in_service {
                in_service.put_back(py, self.top_level())?;
                // The vendor folder of the earlier version comes last: its
                // functions can import a library that no other version has.
                if self.files.is_some() && self.vendor_dir.exists() {
                    py.import("sys")?
                        .getattr("path")?
                        .call_method1("append", (path_text(&self.vendor_dir)?,))?;
                }
            }
            imported
        })
    }

    /// Imports the entry module, so that its decorators register. Gives the
    /// workflow context that the decorators used.
    ///
    /// The caller holds the interpreter lock.
    fn import_entry_module(&self, py: Python<'_>) -> Result<PyWorkflowContext, PythonLoaderError> {
        ensure_cloaca_module(py)?;

        let owner =
            crate::vendor_conflicts::owner_label(Some(self.tenant_id.as_str()), &self.package_name);
        // CLOACINA-T-1048: a module of this package's vendor folder that a
        // package loaded before provides at another version fails the load,
        // before anything of this package goes on sys.path.
        if self.vendor_dir.exists() {
            crate::vendor_conflicts::check_and_register(py, &owner, &self.vendor_dir)?;
        }

        prepare_module_import(
            py,
            self.top_level(),
            &self.workflow_dir,
            &self.vendor_dir,
            &owner,
        )?;

        // Push the workflow context for the @task decorators.
        let context =
            PyWorkflowContext::new(&self.tenant_id, &self.package_name, &self.workflow_name);
        forget_declarations();
        push_workflow_context(context.clone());
        let import_result = import_entry_module(
            py,
            &self.entry_module,
            &self.workflow_dir,
            self.files.is_some(),
        );
        pop_workflow_context();
        import_result.map_err(|e| {
            PythonLoaderError::ImportError(format!(
                "Failed to import '{}': {}",
                self.entry_module, e
            ))
        })?;
        Ok(context)
    }

    /// Puts the triggers, the tasks and the workflow that the import declared
    /// into the scoped runtime. Gives the namespaces of the tasks.
    ///
    /// The caller holds the interpreter lock: the registrations hold Python
    /// functions.
    fn register(
        &self,
        context: &PyWorkflowContext,
    ) -> Result<Vec<TaskNamespace>, PythonLoaderError> {
        let rt = current_runtime().ok_or_else(|| {
            PythonLoaderError::RuntimeError(
                "No Runtime installed for Python workflow import".to_string(),
            )
        })?;
        register_python_triggers(&rt);

        // CLOACINA-T-1224: the reactor subscriptions the module declared with
        // `cloaca.workflow(triggers=[...])`.
        let reactor_subscriptions = crate::workflow::drain_workflow_reactor_subscriptions()
            .map_err(PythonLoaderError::ValidationError)?;

        let (t, p, w) = context.as_components();
        let mut workflow = cloacina::Workflow::new(w);
        workflow.set_tenant(t);
        workflow.set_package(p);
        workflow.set_reactor_subscriptions(reactor_subscriptions.clone());
        let namespaces = add_registered_tasks(&rt, context, &mut workflow)?;

        // CLOACINA-T-0545 M3a: a "reactor library" module declares only
        // `@cloaca.reactor` classes — no tasks. Allow that as long as
        // *something* was registered (tasks OR reactors), since the
        // reconciler will dispatch the reactors into the scheduler
        // post-import.
        if namespaces.is_empty() && rt.reactor_names().is_empty() {
            return Err(PythonLoaderError::RegistrationError(format!(
                "Empty package: importing '{}' registered no tasks and no reactors. \
                 Ensure the module uses @cloaca.task or @cloaca.reactor decorators.",
                self.entry_module
            )));
        }

        // Validate and register the workflow, only if tasks were registered.
        // A reactor-only "library" package skips the workflow registration
        // entirely (workflow validation rejects empty workflows).
        if !namespaces.is_empty() {
            register_workflow(&rt, workflow, namespaces.len(), context)?;
        } else if !reactor_subscriptions.is_empty() {
            return Err(PythonLoaderError::ValidationError(format!(
                "'{}' declares reactor subscriptions with cloaca.workflow(triggers=[...]) \
                 but has no @cloaca.task: a subscription starts a workflow",
                self.entry_module
            )));
        } else {
            tracing::info!(
                "Python reactor-library package imported: {} reactors, no workflow tasks ({}::{}::{})",
                rt.reactor_names().len(),
                t,
                p,
                w
            );
        }

        Ok(namespaces)
    }
}

/// The first part of an entry module: the root of the modules of its package.
fn top_level_of(entry_module: &str) -> &str {
    entry_module.split('.').next().unwrap_or(entry_module)
}

/// Imports the entry module of a package. The modules of the package get an
/// `__import__` of their own, so an import inside a task function finds the
/// version of the task (CLOACINA-T-1724). See `version_modules.py`.
///
/// With `files_stay`, `workflow_dir` goes off `sys.path` after the import. The
/// functions of the package do not need it there, and its files must not
/// answer an import of another package (CLOACINA-T-1740).
fn import_entry_module(
    py: Python<'_>,
    entry_module: &str,
    workflow_dir: &Path,
    files_stay: bool,
) -> PyResult<()> {
    version_modules(py)?
        .getattr("VersionModules")?
        .call1((top_level_of(entry_module), path_text(workflow_dir)?))?
        .call_method1("load", (entry_module,))?;
    if files_stay {
        py.import("sys")?
            .getattr("path")?
            .call_method1("remove", (path_text(workflow_dir)?,))?;
    }
    Ok(())
}

/// The Python module `version_modules.py`.
pub(crate) fn version_modules(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    static VERSION_MODULES: PyOnceLock<Py<PyModule>> = PyOnceLock::new();
    VERSION_MODULES
        .get_or_try_init(py, || {
            PyModule::from_code(
                py,
                c_str!(include_str!("version_modules.py")),
                c"cloacina/version_modules.py",
                c"_cloacina_version_modules",
            )
            .map(Bound::unbind)
        })
        .map(|module| module.bind(py).clone())
}

/// Prepares `sys.modules` and `sys.path` for the import of a package. The
/// import then runs the code of this version and not of an earlier one.
fn prepare_module_import(
    py: Python<'_>,
    top_level: &str,
    workflow_dir: &Path,
    vendor_dir: &Path,
    owner: &str,
) -> Result<(), PythonLoaderError> {
    let sys = py.import("sys")?;
    let path = sys.getattr("path")?;
    evict_cached_modules(&sys, top_level)?;
    prune_stale_path_roots(&path, top_level, workflow_dir, vendor_dir)?;
    append_package_paths(&path, workflow_dir, vendor_dir, owner)
}

/// Drops the declarations that an earlier import left in the lists of the
/// process. These are the triggers (CLOACINA-T-1642), the reactor subscriptions
/// (CLOACINA-T-1224) and the uses of `WorkflowBuilder` (CLOACINA-T-1731).
/// That import failed, or was outside a load. Without this, they go to the
/// package that loads now.
fn forget_declarations() {
    drop(crate::workflow::take_package_builders());
    let _ = crate::workflow::drain_workflow_reactor_subscriptions();
    drop(crate::trigger::drain_python_triggers());
}

/// Removes the cached modules of the package `top_level` from `sys.modules`
/// (CLOACINA-T-0840).
///
/// A PREVIOUS version of this package may have imported the same module tree
/// in this interpreter. A bare import again does nothing, because of
/// `sys.modules`, and registers NOTHING: the decorators do not run again.
/// Tasks in flight of the old version continue: their Python objects stay
/// alive outside `sys.modules`.
fn evict_cached_modules(sys: &Bound<'_, PyModule>, top_level: &str) -> PyResult<()> {
    let modules = module_table(sys)?;
    for key in cached_modules(&modules, top_level) {
        tracing::debug!(
            module = %key,
            "evicting cached module before package (re)import (CLOACI-T-0840)"
        );
        modules.del_item(key)?;
    }
    Ok(())
}

/// The dictionary `sys.modules`.
fn module_table<'py>(sys: &Bound<'py, PyModule>) -> PyResult<Bound<'py, PyDict>> {
    sys.getattr("modules")?
        .cast_into::<PyDict>()
        .map_err(PyErr::from)
}

/// The names of the modules of the package `top_level` in `sys.modules`.
fn cached_modules(modules: &Bound<'_, PyDict>, top_level: &str) -> Vec<String> {
    // Read the keys as a list, not through the Python iterator protocol: with
    // pyo3 0.29 on Linux that iteration errors, and an iterator that keeps
    // erroring never ends while holding the GIL (CLOACINA-T-0966).
    let prefix = format!("{top_level}.");
    modules
        .keys()
        .iter()
        .filter_map(|k| k.extract::<String>().ok())
        .filter(|key| key == top_level || key.starts_with(&prefix))
        .collect()
}

/// The modules of the version of a package that is in service, and
/// `sys.path`, before the import of an earlier version (CLOACINA-T-1639).
struct PackageModules {
    modules: Vec<(String, Py<PyAny>)>,
    path: Vec<String>,
}

impl PackageModules {
    fn of(py: Python<'_>, top_level: &str) -> PyResult<Self> {
        let sys = py.import("sys")?;
        let table = module_table(&sys)?;
        let mut modules = Vec::new();
        for name in cached_modules(&table, top_level) {
            if let Some(module) = table.get_item(&name)? {
                modules.push((name, module.unbind()));
            }
        }
        Ok(Self {
            modules,
            path: sys.getattr("path")?.extract()?,
        })
    }

    /// Removes the modules of the earlier version, and puts those of the
    /// version in service back. The tasks of the earlier version hold their
    /// own modules.
    fn put_back(self, py: Python<'_>, top_level: &str) -> PyResult<()> {
        let sys = py.import("sys")?;
        evict_cached_modules(&sys, top_level)?;
        let table = module_table(&sys)?;
        for (name, module) in self.modules {
            table.set_item(name, module)?;
        }
        let path = sys
            .getattr("path")?
            .cast_into::<PyList>()
            .map_err(PyErr::from)?;
        path.set_slice(0, path.len(), PyList::new(py, self.path)?.as_any())
    }
}

/// Removes the `sys.path` roots, other than the directories of this load,
/// that can resolve the module `top_level` (CLOACINA-T-0840).
///
/// Else an OLD staging directory earlier in `sys.path` wins the new import,
/// and the source of the previous version loads.
fn prune_stale_path_roots(
    path: &Bound<'_, PyAny>,
    top_level: &str,
    workflow_dir: &Path,
    vendor_dir: &Path,
) -> PyResult<()> {
    let entries: Vec<String> = path
        .cast::<PyList>()
        .map_err(PyErr::from)?
        .iter()
        .filter_map(|e| e.extract::<String>().ok())
        .collect();
    for entry in entries {
        let entry_path = Path::new(&entry);
        if entry_path == workflow_dir || entry_path == vendor_dir {
            continue;
        }
        let resolves = entry_path.join(top_level).join("__init__.py").exists()
            || entry_path.join(format!("{top_level}.py")).exists();
        if resolves {
            tracing::debug!(
                path = %entry,
                "pruning stale sys.path root for package (CLOACI-T-0840)"
            );
            path.call_method1("remove", (entry,))?;
        }
    }
    Ok(())
}

/// Appends the workflow directory, and the vendor directory when it exists,
/// to `sys.path`. It appends and does not insert, so that the package does
/// not shadow the stdlib.
///
/// The vendor folders of the earlier versions of the package go behind the new
/// one. So a library that no version imported yet comes from this version.
fn append_package_paths(
    path: &Bound<'_, PyAny>,
    workflow_dir: &Path,
    vendor_dir: &Path,
    owner: &str,
) -> Result<(), PythonLoaderError> {
    path.call_method1("append", (path_text(workflow_dir)?,))?;
    if vendor_dir.exists() {
        path.call_method1("append", (path_text(vendor_dir)?,))?;
        for earlier in crate::vendor_conflicts::other_folders_of(owner, vendor_dir) {
            let earlier = path_text(&earlier)?.to_string();
            if path.contains(&earlier)? {
                path.call_method1("remove", (&earlier,))?;
                path.call_method1("append", (&earlier,))?;
            }
        }
    }
    Ok(())
}

/// A path as the text that goes on `sys.path`.
fn path_text(path: &Path) -> PyResult<&str> {
    path.to_str().ok_or_else(|| {
        pyo3::exceptions::PyValueError::new_err(format!("the path {} is not UTF-8", path.display()))
    })
}

/// Drains the triggers that the `@cloaca.trigger` decorators recorded
/// during the import, and puts each one into the runtime.
fn register_python_triggers(rt: &Runtime) {
    for trigger_def in crate::trigger::drain_python_triggers() {
        let trigger_name = trigger_def.name.clone();
        // CLOACINA-T-1292: the provider member, when the decorator
        // names one, else the decorated function.
        let wrapper = trigger_def.to_trigger();
        // The constructor returns the same Arc'd wrapper each time — the
        // PythonTriggerWrapper is Send+Sync and holds a PyObject that's
        // accessed only under the GIL.
        rt.register_trigger(trigger_name.clone(), move || wrapper.clone());
        tracing::info!("Registered Python trigger: {}", trigger_name);
    }
}

/// Adds each task of the runtime in the namespace of `context` to
/// `workflow`. Gives the namespaces of those tasks.
fn add_registered_tasks(
    rt: &Runtime,
    context: &PyWorkflowContext,
    workflow: &mut cloacina::Workflow,
) -> Result<Vec<TaskNamespace>, PythonLoaderError> {
    let (t, p, w) = context.as_components();
    let mut namespaces = Vec::new();
    for namespace in rt.task_namespaces() {
        if namespace.tenant_id == t
            && namespace.package_name == p
            && namespace.workflow_id == w
            && let Some(task_instance) = rt.get_task(&namespace)
        {
            namespaces.push(namespace.clone());
            workflow.add_task(task_instance).map_err(|e| {
                PythonLoaderError::RegistrationError(format!("Failed to add task: {}", e))
            })?;
        }
    }
    Ok(namespaces)
}

/// Validates the workflow and registers it in the runtime.
fn register_workflow(
    rt: &Runtime,
    workflow: cloacina::Workflow,
    task_count: usize,
    context: &PyWorkflowContext,
) -> Result<(), PythonLoaderError> {
    workflow.validate().map_err(|e| {
        PythonLoaderError::ValidationError(format!("Workflow validation failed: {}", e))
    })?;
    let final_workflow = workflow.finalize();
    let workflow_name = final_workflow.name().to_string();
    rt.register_workflow(workflow_name, move || final_workflow.clone());
    let (t, p, w) = context.as_components();
    tracing::info!(
        "Python workflow imported: {} tasks registered for {}::{}::{}",
        task_count,
        t,
        p,
        w
    );
    Ok(())
}

/// Imports a Python computation graph module and gives the graph name.
///
/// The module must use `ComputationGraphBuilder` and `@node` decorators. At
/// `__exit__`, `ComputationGraphBuilder` registers the graph executor in
/// `GRAPH_EXECUTORS`. This function imports the module, so the registration
/// occurs. It gives the registered graph name. The reconciler then gets the
/// executor and wraps it.
///
/// The triggers that the module declares with `@cloaca.trigger` go into
/// `runtime`, as those of a workflow module do (CLOACINA-T-1645).
///
/// # Errors
///
/// Returns `PythonLoaderError::RuntimeError` when the interpreter has a wedge, or when the import
/// passes its deadline.
/// Returns `PythonLoaderError::ImportError` when a package file shadows a stdlib module, or when
/// the import fails.
/// Returns `PythonLoaderError::RegistrationError` when the import registers no graph with the name
/// `graph_name`.
/// Returns `PythonLoaderError::ValidationError` when the module subscribes a workflow to a reactor:
/// a graph module has no workflow.
pub fn import_python_computation_graph(
    workflow_dir: &Path,
    vendor_dir: &Path,
    entry_module: &str,
    graph_name: &str,
    // CLOACINA-T-0921: whose import this is. Stamped onto every `@graph` /
    // `@*_accumulator` registration the import triggers, so two tenants'
    // same-named graphs no longer share one executor slot.
    tenant_id: Option<&str>,
    package_name: Option<&str>,
    runtime: Arc<Runtime>,
) -> Result<String, PythonLoaderError> {
    GraphImport {
        workflow_dir: workflow_dir.to_path_buf(),
        vendor_dir: vendor_dir.to_path_buf(),
        entry_module: entry_module.to_string(),
        graph_name: graph_name.to_string(),
        registration_scope: RegistrationScope::new(tenant_id, package_name),
        package: tenant_id
            .zip(package_name)
            .map(|(tenant_id, package)| ImportedPackage {
                tenant_id: tenant_id.to_string(),
                package: package.to_string(),
                workflow: None,
            }),
        files: None,
    }
    .start(runtime)
}

/// One import of a Python graph package, on its own import thread.
pub(crate) struct GraphImport {
    pub(crate) workflow_dir: PathBuf,
    pub(crate) vendor_dir: PathBuf,
    pub(crate) entry_module: String,
    pub(crate) graph_name: String,
    /// CLOACINA-T-0921: whose import this is, stamped onto every registration.
    pub(crate) registration_scope: RegistrationScope,
    /// CLOACINA-T-1731: the owner of what a `WorkflowBuilder` registers.
    pub(crate) package: Option<ImportedPackage>,
    /// The files of the package, as in [`WorkflowImport`].
    pub(crate) files: Option<Arc<PackageFiles>>,
}

impl GraphImport {
    /// Checks the package, then runs the import on a new thread and waits for
    /// it. The errors are those of [`import_python_computation_graph`].
    pub(crate) fn start(self, runtime: Arc<Runtime>) -> Result<String, PythonLoaderError> {
        let Self {
            workflow_dir,
            vendor_dir,
            entry_module,
            graph_name,
            registration_scope,
            package,
            files,
        } = self;
        crate::import_guard::ensure_python_runtime_usable(&graph_name)?;
        validate_no_stdlib_shadowing(&workflow_dir, &vendor_dir)?;

        let vendor_owner = crate::vendor_conflicts::owner_label(
            registration_scope.tenant_id.as_deref(),
            registration_scope
                .package
                .as_deref()
                .unwrap_or(graph_name.as_str()),
        );
        let timeout = import_timeout();

        // CLOACINA-T-0919: same import-hang ladder as the workflow path.
        let ident = ImportThreadIdent::new();
        let thread_ident = ident.clone();
        let supervise_label = graph_name.clone();

        // CLOACINA-T-0925: carry the caller's provider scope onto the import thread.
        let provider_scope = provider_scope_of_caller();

        let _one_import = one_import_at_a_time();
        let handle = std::thread::spawn(move || -> Result<String, PythonLoaderError> {
            let _scope =
                ScopedRuntime::new(runtime.clone()).map_err(PythonLoaderError::RuntimeError)?;
            let _registration =
                crate::registration_scope::ScopedRegistration::new(registration_scope);
            let _package = ScopedPackage::new(package);
            let files_stay = files.is_some();
            let _files = ScopedFiles::new(files);
            let _provider_scope = enter_provider_scope(provider_scope);
            Python::attach(|py| {
                thread_ident.record(py);
                ensure_cloaca_module(py)?;

                // CLOACINA-T-1048: the same conflict rule as the workflow path.
                if vendor_dir.exists() {
                    crate::vendor_conflicts::check_and_register(py, &vendor_owner, &vendor_dir)?;
                }

                prepare_module_import(
                    py,
                    top_level_of(&entry_module),
                    &workflow_dir,
                    &vendor_dir,
                    &vendor_owner,
                )?;
                forget_declarations();
                crate::computation_graph::forget_graph_executor(&graph_name);

                // Import the module — ComputationGraphBuilder.__exit__ registers the executor
                import_entry_module(py, &entry_module, &workflow_dir, files_stay).map_err(|e| {
                    PythonLoaderError::ImportError(format!(
                        "Failed to import computation graph module '{}': {}",
                        entry_module, e
                    ))
                })?;

                // Verify the graph was registered
                let executor = crate::computation_graph::get_graph_executor(&graph_name);
                if executor.is_none() {
                    return Err(PythonLoaderError::RegistrationError(format!(
                        "Computation graph '{}' was not registered after importing '{}'. \
                         Ensure the module uses ComputationGraphBuilder with matching graph name.",
                        graph_name, entry_module
                    )));
                }

                refuse_subscriptions_of_graph(&graph_name, &entry_module)?;
                register_python_triggers(&runtime);

                tracing::info!("Python computation graph imported: '{}'", graph_name);

                Ok(graph_name)
            })
        });

        supervise_import(&supervise_label, handle, ident, timeout)
    }
}

/// Refuses a graph module that calls `cloaca.workflow(triggers=[...])`. The
/// call subscribes the workflow of a package to a reactor, and a graph package
/// loads no workflow (CLOACINA-T-1645).
fn refuse_subscriptions_of_graph(
    graph_name: &str,
    entry_module: &str,
) -> Result<(), PythonLoaderError> {
    let subscriptions = crate::workflow::drain_workflow_reactor_subscriptions()
        .map_err(PythonLoaderError::ValidationError)?;
    let Some(first) = subscriptions.first() else {
        return Ok(());
    };
    Err(PythonLoaderError::ValidationError(format!(
        "'{entry_module}' subscribes a workflow to reactor '{}' with \
         cloaca.workflow(triggers=[...]), but the package loads the computation graph \
         '{graph_name}' and no workflow. Put the call and the tasks of the workflow in a \
         package of their own, with workflow_name and no graph_name in package.toml. To run \
         this graph from the reactor, give the reactor to ComputationGraphBuilder(reactor=...)",
        first.reactor
    )))
}

/// The Python binding `cloaca.var(name)`. It reads the environment variable
/// `CLOACINA_VAR_{NAME}`. A missing variable raises `KeyError`.
#[pyfunction]
#[pyo3(name = "var")]
pub(crate) fn py_var(name: &str) -> PyResult<String> {
    cloacina::var(name).map_err(|e| pyo3::exceptions::PyKeyError::new_err(e.to_string()))
}

/// The Python binding `cloaca.var_or(name, default)`. It reads the variable,
/// or gives `default`.
#[pyfunction]
#[pyo3(name = "var_or")]
pub(crate) fn py_var_or(name: &str, default: &str) -> String {
    cloacina::var_or(name, default)
}
