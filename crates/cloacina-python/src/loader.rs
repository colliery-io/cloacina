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

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};
use std::path::Path;

use super::task::{pop_workflow_context, push_workflow_context};
use super::workflow_context::PyWorkflowContext;
use cloacina::runtime::Runtime;
use cloacina::task::TaskNamespace;
use std::sync::Arc;

use crate::import_guard::{ImportThreadIdent, import_timeout, supervise_import};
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
    #[error("Python import failed: {0}")]
    ImportError(String),

    #[error("Workflow validation failed: {0}")]
    ValidationError(String),

    #[error("Task registration failed: {0}")]
    RegistrationError(String),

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

/// Does the same as [`import_and_register_python_workflow`], with a given
/// `workflow_name`.
pub fn import_and_register_python_workflow_named(
    workflow_dir: &Path,
    vendor_dir: &Path,
    entry_module: &str,
    package_name: &str,
    workflow_name: &str,
    tenant_id: &str,
    runtime: Arc<Runtime>,
) -> Result<Vec<TaskNamespace>, PythonLoaderError> {
    // A wedged interpreter cannot run another import — fail fast instead of
    // parking a thread on a GIL that will never be released (CLOACINA-T-0919).
    crate::import_guard::ensure_python_runtime_usable(package_name)?;

    // SECURITY: Check for stdlib shadowing before importing
    validate_no_stdlib_shadowing(workflow_dir, vendor_dir)?;

    let workflow_dir = workflow_dir.to_path_buf();
    let vendor_dir = vendor_dir.to_path_buf();
    let entry_module = entry_module.to_string();
    let package_name = package_name.to_string();
    let workflow_name = workflow_name.to_string();
    let tenant_id = tenant_id.to_string();
    let timeout = import_timeout();

    // CLOACINA-T-0919: the supervisor needs the import thread's Python thread id
    // so it can inject an async exception if module-scope code never returns.
    let ident = ImportThreadIdent::new();
    let thread_ident = ident.clone();
    let supervise_label = package_name.clone();

    // PyO3 operations must happen on a thread that can acquire the GIL.
    // Wrap in a timeout to catch infinite loops during import.
    // CLOACINA-T-0925: the loader installs the package's provider scope on the
    // calling thread; capture it here so the import thread we are about to spawn
    // resolves `cloaca.constructor(from = ..)` against THIS package's staged
    // providers (a thread-local does not follow a thread hop).
    let provider_scope = provider_scope_of_caller();

    let handle = std::thread::spawn(move || -> Result<Vec<TaskNamespace>, PythonLoaderError> {
        // Install the scoped runtime on this worker thread so every
        // @task/@trigger/@workflow_builder registration triggered by the
        // import below resolves it via `current_runtime()`.
        let _scope =
            ScopedRuntime::new(runtime.clone()).map_err(PythonLoaderError::RuntimeError)?;
        // CLOACINA-T-0921: stamp every registration this import triggers with the
        // owning tenant + package.
        let _registration = crate::registration_scope::ScopedRegistration::for_package(
            Some(tenant_id.as_str()),
            Some(package_name.as_str()),
        );
        // CLOACINA-T-0925: whose providers this import resolves against.
        let _provider_scope = enter_provider_scope(provider_scope);
        Python::attach(|py| {
            // 0. Publish this thread's Python ident BEFORE any user code runs,
            //    so a module-scope hang is interruptible (CLOACINA-T-0919).
            thread_ident.record(py);

            // 1. Ensure cloaca module is available
            ensure_cloaca_module(py)?;

            // 1b. CLOACINA-T-1048: a module of this package's vendor folder
            //     that a package loaded before provides at another version
            //     fails the load, before anything of this package goes on
            //     sys.path.
            if vendor_dir.exists() {
                crate::vendor_conflicts::check_and_register(
                    py,
                    &crate::vendor_conflicts::owner_label(Some(tenant_id.as_str()), &package_name),
                    &vendor_dir,
                )?;
            }

            // 2. Add paths to sys.path (append, not insert — avoid shadowing stdlib)
            let sys = py.import("sys")?;
            let path = sys.getattr("path")?;

            // CLOACINA-T-0840: a PREVIOUS version of this package may have
            // imported the same module tree in this interpreter — a bare
            // re-import would be a sys.modules no-op and register NOTHING
            // (the decorators never re-run), silently loading an empty
            // workflow. Evict the package's module subtree and prune stale
            // sys.path roots that can still resolve it, so THIS version's
            // source actually executes. In-flight tasks from the old version
            // are unaffected — their Arc'd PyObjects stay alive independent
            // of sys.modules.
            let top_level = entry_module
                .split('.')
                .next()
                .unwrap_or(entry_module.as_str())
                .to_string();
            {
                // Read the keys as a list, not through the Python iterator
                // protocol: with pyo3 0.29 on Linux that iteration errors, and
                // an iterator that keeps erroring never ends while holding the
                // GIL (CLOACINA-T-0966).
                let modules = sys
                    .getattr("modules")?
                    .cast_into::<PyDict>()
                    .map_err(PyErr::from)?;
                let keys: Vec<String> = modules
                    .keys()
                    .iter()
                    .filter_map(|k| k.extract::<String>().ok())
                    .collect();
                let prefix = format!("{top_level}.");
                for key in keys {
                    if key == top_level || key.starts_with(&prefix) {
                        tracing::debug!(
                            module = %key,
                            "evicting cached module before package (re)import (CLOACI-T-0840)"
                        );
                        modules.call_method1("__delitem__", (key,))?;
                    }
                }

                // Prune sys.path roots (other than this load's dirs) that can
                // resolve the top-level module — without this, an OLD staging
                // dir earlier in sys.path would win the fresh import and load
                // the previous version's source.
                let entries: Vec<String> = path
                    .cast::<PyList>()
                    .map_err(PyErr::from)?
                    .iter()
                    .filter_map(|e| e.extract::<String>().ok())
                    .collect();
                for entry in entries {
                    let entry_path = std::path::Path::new(&entry);
                    if entry_path == workflow_dir.as_path() || entry_path == vendor_dir.as_path() {
                        continue;
                    }
                    let resolves = entry_path.join(&top_level).join("__init__.py").exists()
                        || entry_path.join(format!("{top_level}.py")).exists();
                    if resolves {
                        tracing::debug!(
                            path = %entry,
                            "pruning stale sys.path root for package (CLOACI-T-0840)"
                        );
                        path.call_method1("remove", (entry,))?;
                    }
                }
            }

            path.call_method1(
                "append",
                (workflow_dir
                    .to_str()
                    .ok_or(PythonLoaderError::RuntimeError(
                        "Invalid workflow_dir path".to_string(),
                    ))?,),
            )?;
            if vendor_dir.exists() {
                path.call_method1(
                    "append",
                    (vendor_dir.to_str().ok_or(PythonLoaderError::RuntimeError(
                        "Invalid vendor_dir path".to_string(),
                    ))?,),
                )?;
            }

            // 3. Push workflow context for @task decorators
            let context = PyWorkflowContext::new(&tenant_id, &package_name, &workflow_name);
            // CLOACINA-T-1224: drop subscriptions an earlier import left
            // (one that failed, or a module imported outside a load).
            let _ = crate::workflow::drain_workflow_reactor_subscriptions();
            push_workflow_context(context.clone());

            // 4. Import entry module — @task decorators fire, tasks registered
            let import_result = py.import(entry_module.as_str());
            if let Err(e) = import_result {
                pop_workflow_context();
                return Err(PythonLoaderError::ImportError(format!(
                    "Failed to import '{}': {}",
                    entry_module, e
                )));
            }

            // 5. Pop context
            pop_workflow_context();

            // 5b. Drain any Python triggers registered via @cloaca.trigger decorators
            //     during the module import, wrap them, and register into the scoped Runtime.
            let rt = current_runtime().ok_or_else(|| {
                PythonLoaderError::RuntimeError(
                    "No Runtime installed for Python workflow import".to_string(),
                )
            })?;
            let python_triggers = crate::trigger::drain_python_triggers();
            for trigger_def in python_triggers {
                let trigger_name = trigger_def.name.clone();
                // CLOACINA-T-1292: the provider member, when the decorator
                // names one, else the decorated function.
                let wrapper = trigger_def.to_trigger();
                // The constructor returns the same Arc'd wrapper each time — the
                // PythonTriggerWrapper is Send+Sync and holds a PyObject that's
                // accessed only under the GIL.
                let wrapper_for_closure = wrapper.clone();
                rt.register_trigger(trigger_name.clone(), move || wrapper_for_closure.clone());
                tracing::info!("Registered Python trigger: {}", trigger_name);
            }

            // 5c. CLOACINA-T-1224: the reactor subscriptions the module
            //     declared with `cloaca.workflow(triggers=[...])`.
            let reactor_subscriptions = crate::workflow::drain_workflow_reactor_subscriptions()
                .map_err(PythonLoaderError::ValidationError)?;

            // 6. Collect registered tasks (from the scoped Runtime) and build workflow.
            let (t, p, w) = context.as_components();

            let mut namespaces = Vec::new();
            let mut workflow = cloacina::Workflow::new(w);
            workflow.set_tenant(t);
            workflow.set_package(p);
            workflow.set_reactor_subscriptions(reactor_subscriptions.clone());

            // Scan the Runtime's task namespaces for matches. We don't have a
            // filter API yet, so enumerate through known namespace prefixes by
            // probing the task registry via a lightweight iteration helper.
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

            // CLOACINA-T-0545 M3a: a "reactor library" module declares only
            // `@cloaca.reactor` classes — no tasks. Allow that as long as
            // *something* was registered (tasks OR reactors), since the
            // reconciler will dispatch the reactors into the scheduler
            // post-import.
            if namespaces.is_empty() && rt.reactor_names().is_empty() {
                return Err(PythonLoaderError::RegistrationError(format!(
                    "Empty package: importing '{}' registered no tasks and no reactors. \
                     Ensure the module uses @cloaca.task or @cloaca.reactor decorators.",
                    entry_module
                )));
            }

            // 7. Validate and register workflow — only if tasks were
            //    registered. A reactor-only "library" package skips the
            //    workflow registration entirely (workflow validation
            //    rejects empty workflows).
            if !namespaces.is_empty() {
                workflow.validate().map_err(|e| {
                    PythonLoaderError::ValidationError(format!("Workflow validation failed: {}", e))
                })?;
                let final_workflow = workflow.finalize();
                let workflow_name = final_workflow.name().to_string();
                rt.register_workflow(workflow_name, move || final_workflow.clone());
                tracing::info!(
                    "Python workflow imported: {} tasks registered for {}::{}::{}",
                    namespaces.len(),
                    t,
                    p,
                    w
                );
            } else if !reactor_subscriptions.is_empty() {
                return Err(PythonLoaderError::ValidationError(format!(
                    "'{}' declares reactor subscriptions with cloaca.workflow(triggers=[...]) \
                     but has no @cloaca.task: a subscription starts a workflow",
                    entry_module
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
        })
    });

    // Wait with timeout — and, on timeout, escalate through the interrupt →
    // surface ladder instead of abandoning a GIL-holding thread (CLOACINA-T-0919).
    supervise_import(&supervise_label, handle, ident, timeout)
}

/// Imports a Python computation graph module and gives the graph name.
///
/// The module must use `ComputationGraphBuilder` and `@node` decorators. At
/// `__exit__`, `ComputationGraphBuilder` registers the graph executor in
/// `GRAPH_EXECUTORS`. This function imports the module, so the registration
/// occurs. It gives the registered graph name. The reconciler then gets the
/// executor and wraps it.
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
    crate::import_guard::ensure_python_runtime_usable(graph_name)?;
    validate_no_stdlib_shadowing(workflow_dir, vendor_dir)?;

    let workflow_dir = workflow_dir.to_path_buf();
    let vendor_dir = vendor_dir.to_path_buf();
    let entry_module = entry_module.to_string();
    let graph_name = graph_name.to_string();
    // CLOACINA-T-0921: whose import this is, stamped onto every registration.
    let registration_scope =
        crate::registration_scope::RegistrationScope::new(tenant_id, package_name);
    let vendor_owner = crate::vendor_conflicts::owner_label(
        tenant_id,
        package_name.unwrap_or(graph_name.as_str()),
    );
    let timeout = import_timeout();

    // CLOACINA-T-0919: same import-hang ladder as the workflow path.
    let ident = ImportThreadIdent::new();
    let thread_ident = ident.clone();
    let supervise_label = graph_name.clone();

    // CLOACINA-T-0925: carry the caller's provider scope onto the import thread.
    let provider_scope = provider_scope_of_caller();

    let handle = std::thread::spawn(move || -> Result<String, PythonLoaderError> {
        let _scope =
            ScopedRuntime::new(runtime.clone()).map_err(PythonLoaderError::RuntimeError)?;
        let _registration = crate::registration_scope::ScopedRegistration::new(registration_scope);
        let _provider_scope = enter_provider_scope(provider_scope);
        Python::attach(|py| {
            thread_ident.record(py);
            ensure_cloaca_module(py)?;

            // CLOACINA-T-1048: the same conflict rule as the workflow path.
            if vendor_dir.exists() {
                crate::vendor_conflicts::check_and_register(py, &vendor_owner, &vendor_dir)?;
            }

            let sys = py.import("sys")?;
            let path = sys.getattr("path")?;
            path.call_method1(
                "append",
                (workflow_dir
                    .to_str()
                    .ok_or(PythonLoaderError::RuntimeError(
                        "Invalid workflow_dir path".to_string(),
                    ))?,),
            )?;
            if vendor_dir.exists() {
                path.call_method1(
                    "append",
                    (vendor_dir.to_str().ok_or(PythonLoaderError::RuntimeError(
                        "Invalid vendor_dir path".to_string(),
                    ))?,),
                )?;
            }

            // Import the module — ComputationGraphBuilder.__exit__ registers the executor
            py.import(entry_module.as_str()).map_err(|e| {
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

            tracing::info!("Python computation graph imported: '{}'", graph_name);

            Ok(graph_name)
        })
    });

    supervise_import(&supervise_label, handle, ident, timeout)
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
