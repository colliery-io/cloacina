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

//! The Python integration of Cloacina.
//!
//! This crate gives the PyO3 bindings: [`PyContext`], [`PyWorkflowBuilder`],
//! [`PyTaskHandle`], [`TaskDecorator`] (`@task`), and [`PythonTaskWrapper`]
//! (it implements [`cloacina::Task`]). The `@task` decorator and the
//! `WorkflowBuilder` context manager are in this crate. The `cloaca` Python
//! wheel exports them through its `#[pymodule]` definition.

// CLOACINA-T-1585: CI fails on a public item with no doc, and on a
// function that returns `Result` with no `# Errors` section.
#![warn(missing_docs)]
#![warn(clippy::missing_errors_doc)]

// Computation graph bindings
pub mod computation_graph;
#[cfg(test)]
mod computation_graph_tests;

// Concrete PyO3 bindings
pub mod constructor;
pub mod context;
mod dropped_graphs;
mod gil;
pub mod import_guard;
pub mod loader;
pub mod namespace;
pub mod reactor;
pub mod task;
pub mod trigger;
pub mod trigger_rules;
pub mod workflow;
pub mod workflow_context;

// Re-exports: PyO3 bindings
pub use context::PyContext;
pub use dropped_graphs::take_package_warnings;
pub use namespace::PyTaskNamespace;
pub use task::{PyTaskHandle, PythonTaskWrapper, TaskDecorator, task as task_decorator};
pub use workflow::{PyWorkflow, PyWorkflowBuilder, py_register_workflow, take_package_builders};
pub use workflow_context::PyWorkflowContext;

// Re-exports: trigger bindings.
// `PyTriggerResult` is the canonical `skip/fire` API from
// `bindings::trigger`; the older `should_fire/context` shape was
// removed in CLOACINA-T-0557 Bug 5 / CLOACINA-T-0555 T1 consolidation.
pub use bindings::trigger::PyTriggerResult;
pub use trigger::{
    PythonTriggerDef, PythonTriggerWrapper, TriggerDecorator, drain_python_triggers,
    trigger as trigger_decorator,
};

// Re-exports: loader
pub use loader::{
    PythonLoaderError, ensure_cloaca_module, import_and_register_python_workflow,
    import_python_computation_graph,
};

// Python API wrapper types (PyDefaultRunner, PyDatabaseAdmin, etc.)
pub mod bindings;

// Unpacks `.cloacina` archives for the Python loader. Previously lived in
// cloacina core under `registry/loader/python_loader`; moved here in
// CLOACINA-T-0529 phase B because it's Python-specific.
mod package_files;
pub mod package_loader;
pub mod vendor_conflicts;

/// Gives the version of the Python interpreter that this process links
/// (`"3.11.9"`). It reads a constant of libpython. Thus it needs no
/// interpreter lock, and it works before the interpreter starts.
pub fn interpreter_version() -> String {
    // SAFETY: `Py_GetVersion` returns a pointer to a static NUL-terminated
    // string. It can be called before `Py_Initialize` and without the GIL.
    let full = unsafe { std::ffi::CStr::from_ptr(pyo3::ffi::Py_GetVersion()) }
        .to_string_lossy()
        .to_string();
    full.split_whitespace().next().unwrap_or("").to_string()
}

// Implementation of `cloacina::python_runtime::PythonRuntime`. The server
// calls `install()` at startup to register this crate's impl into the
// cloacina-core dispatch slot.
mod runtime_impl;
pub use runtime_impl::{CloacinaPythonRuntime, install};

// Thread-local "current Runtime" slot used by decorator/loader paths to
// register into a scoped Runtime rather than cloacina's process-globals.
pub mod registration_scope;
pub mod runtime_scope;
pub use runtime_scope::{ScopedRuntime, current_runtime};

// PyO3 module entry point for the `cloaca` Python wheel. Maturin points
// at this crate to build the standalone pip-installable wheel. Moved
// here from cloacina core in CLOACINA-T-0529.
use pyo3::prelude::*;

/// Registers the AUTHORING API of `cloaca` on a module (COLLIERY-I-0136).
///
/// This function is the ONE source of each symbol of the authoring API. The
/// symbols include `@cloaca.task`, `cloaca.workflow`, the trigger, reactor
/// and accumulator decorators, `RetryPolicy` and `cloaca.var`. BOTH
/// entry points call it: the maturin `#[pymodule]` below (the pip wheel) and
/// `loader::ensure_cloaca_module` (the embedded server). Thus the wheel and
/// the server always have the same symbols. A difference between them caused
/// the `state_accumulator` failure in production, and the missing `py_var` in
/// the wheel.
///
/// `cloaca` in the server is ONLY the authoring API. The symbols for a host
/// (`PyDefaultRunner`, the admin classes) are intentionally NOT part of it.
/// Only the wheel `#[pymodule]` registers them. The server never gives a
/// runner, because the server IS the runner.
pub(crate) fn register_authoring(m: &Bound<'_, PyModule>) -> PyResult<()> {
    // CLOACINA-T-0896: wire packaged polling accumulators to their in-process
    // Python poll fn (no FFI). Idempotent across embeddings.
    computation_graph::install_polling_accumulator_builder();

    m.add_class::<context::PyContext>()?;

    m.add_function(wrap_pyfunction!(task::task_py, m)?)?;
    m.add_class::<task::PyTaskHandle>()?;
    m.add_class::<task::TaskDecorator>()?;

    // CLOACINA-T-0831: packaged constructor-provider consumption (mirrors Rust's `constructor!`).
    m.add_function(wrap_pyfunction!(constructor::constructor, m)?)?;

    // CLOACINA-T-0763: Python trigger-rule builders (parity with Rust's DSL).
    m.add_function(wrap_pyfunction!(trigger_rules::context_value, m)?)?;
    m.add_function(wrap_pyfunction!(trigger_rules::task_success, m)?)?;
    m.add_function(wrap_pyfunction!(trigger_rules::task_failed, m)?)?;
    m.add_function(wrap_pyfunction!(trigger_rules::task_skipped, m)?)?;
    m.add_function(wrap_pyfunction!(trigger_rules::all_of, m)?)?;
    m.add_function(wrap_pyfunction!(trigger_rules::any_of, m)?)?;
    m.add_function(wrap_pyfunction!(trigger_rules::none_of, m)?)?;
    m.add_function(wrap_pyfunction!(trigger_rules::always, m)?)?;

    m.add_function(wrap_pyfunction!(trigger::trigger, m)?)?;
    m.add_class::<bindings::trigger::PyTriggerResult>()?;
    m.add_class::<trigger::TriggerDecorator>()?;

    m.add_function(wrap_pyfunction!(reactor::reactor, m)?)?;
    // CLOACINA-T-1224: a packaged workflow's reactor subscriptions,
    // `cloaca.workflow(triggers=[cloaca.reactor("name", when=...)])`.
    m.add_class::<reactor::PyReactorSubscription>()?;
    m.add_function(wrap_pyfunction!(workflow::workflow_declaration, m)?)?;

    m.add_class::<workflow::PyWorkflowBuilder>()?;
    m.add_class::<workflow::PyWorkflow>()?;
    m.add_function(wrap_pyfunction!(workflow::py_register_workflow, m)?)?;
    // CLOACINA-T-0760: declared-params decorator (runtime no-op; parsed from source).
    m.add_class::<workflow::PyWorkflowParamsDecorator>()?;
    m.add_function(wrap_pyfunction!(workflow::workflow_params, m)?)?;
    // CLOACINA-T-0859: declared-secrets decorator (runtime no-op; parsed from source).
    m.add_class::<workflow::PyWorkflowSecretsDecorator>()?;
    m.add_function(wrap_pyfunction!(workflow::workflow_secrets, m)?)?;
    m.add_function(wrap_pyfunction!(workflow::boundary_schema, m)?)?;

    m.add_class::<namespace::PyTaskNamespace>()?;
    m.add_class::<workflow_context::PyWorkflowContext>()?;

    m.add_class::<bindings::value_objects::PyRetryPolicy>()?;
    m.add_class::<bindings::value_objects::PyRetryPolicyBuilder>()?;
    m.add_class::<bindings::value_objects::PyBackoffStrategy>()?;
    m.add_class::<bindings::value_objects::PyRetryCondition>()?;

    m.add_class::<computation_graph::PyComputationGraphBuilder>()?;
    m.add_function(wrap_pyfunction!(computation_graph::node, m)?)?;
    m.add_function(wrap_pyfunction!(
        computation_graph::passthrough_accumulator_decorator,
        m
    )?)?;
    m.add_function(wrap_pyfunction!(
        computation_graph::stream_accumulator_decorator,
        m
    )?)?;
    m.add_function(wrap_pyfunction!(
        computation_graph::polling_accumulator_decorator,
        m
    )?)?;
    m.add_function(wrap_pyfunction!(
        computation_graph::batch_accumulator_decorator,
        m
    )?)?;
    m.add_function(wrap_pyfunction!(
        computation_graph::state_accumulator_decorator,
        m
    )?)?;

    // Variable registry — `cloaca.var` / `cloaca.var_or`.
    m.add_function(wrap_pyfunction!(loader::py_var, m)?)?;
    m.add_function(wrap_pyfunction!(loader::py_var_or, m)?)?;

    Ok(())
}

#[pymodule]
fn cloaca(m: &Bound<'_, PyModule>) -> PyResult<()> {
    // Install a process-default ScopedRuntime for standalone Python usage
    // (tutorials, scripts, tests that import cloaca directly). Without this,
    // module-level `@cloaca.task` and `WorkflowBuilder.__exit__` fail because
    // the decorator/lifecycle code looks up the current Runtime via the
    // thread-local slot in `runtime_scope`. The server loader path installs
    // its own ScopedRuntime on a dedicated loader thread; this default is
    // thread-local to the import thread and does not conflict with that.
    if runtime_scope::current_runtime().is_none() {
        let rt = std::sync::Arc::new(cloacina::Runtime::empty());
        let guard = runtime_scope::ScopedRuntime::new(rt)
            .expect("install process-default Runtime in cloaca pymodule init");
        std::mem::forget(guard);
    }

    // The shared authorship contract — the single source of truth (see
    // `register_authoring`; the server's `ensure_cloaca_module` calls the same fn).
    register_authoring(m)?;

    // Host/embedding-only surface — the pip wheel additionally embeds a runner
    // and admin API. These are NOT part of the authorship contract, so the
    // synthetic server module deliberately omits them.
    m.add_class::<bindings::runner::PyDefaultRunner>()?;
    m.add_class::<bindings::runner::PyWorkflowResult>()?;
    m.add_class::<bindings::runner::PyTaskResult>()?;
    m.add_class::<bindings::context::PyDefaultRunnerConfig>()?;

    // COLLIERY-I-0139 (segfault class): join ALL runtime threads via atexit,
    // BEFORE interpreter finalization begins. This is the structural guarantee
    // that no runtime thread can decref a PyObject into a finalizing
    // interpreter — a user forgetting `runner.shutdown()` is now safe.
    m.add_function(wrap_pyfunction!(
        bindings::runner::_shutdown_all_runners,
        m
    )?)?;
    let atexit = m.py().import("atexit")?;
    atexit.call_method1("register", (m.getattr("_shutdown_all_runners")?,))?;

    #[cfg(feature = "postgres")]
    {
        m.add_class::<bindings::admin::PyDatabaseAdmin>()?;
        m.add_class::<bindings::admin::PyTenantConfig>()?;
        m.add_class::<bindings::admin::PyTenantCredentials>()?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::ffi::c_str;

    #[test]
    fn test_python_workflow_via_with_gil() {
        Python::initialize();
        Python::attach(|py| {
            // Install a scoped Runtime so @task registers into it rather
            // than the process-global registry (CLOACINA-T-0509 step 2).
            let rt = std::sync::Arc::new(cloacina::Runtime::empty());
            let _scope =
                runtime_scope::ScopedRuntime::new(rt.clone()).expect("ScopedRuntime install");

            // Push a workflow context
            task::push_workflow_context(PyWorkflowContext::new(
                "public",
                "embedded",
                "test_py_workflow",
            ));

            // Create and register a task via the @task decorator
            let decorator = task::task(
                py,
                Some("greet".to_string()),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                false,
            )
            .unwrap();

            let func = py.eval(c_str!("lambda ctx: ctx"), None, None).unwrap();
            decorator.__call__(py, func.into()).unwrap();

            // Pop context
            task::pop_workflow_context();

            // Verify the task was registered in the scoped Runtime
            let ns =
                cloacina::TaskNamespace::new("public", "embedded", "test_py_workflow", "greet");
            let task_instance = rt
                .get_task(&ns)
                .expect("Python task should be registered in the scoped Runtime");
            assert_eq!(task_instance.id(), "greet");
            assert!(task_instance.dependencies().is_empty());
        });
    }

    #[test]
    fn test_ensure_cloaca_module_registers_in_sys_modules() {
        Python::initialize();
        Python::attach(|py| {
            loader::ensure_cloaca_module(py).unwrap();

            let sys = py.import("sys").unwrap();
            let modules = sys.getattr("modules").unwrap();
            assert!(
                modules.contains("cloaca").unwrap(),
                "cloaca should be registered in sys.modules"
            );

            // Verify the synthetic server module exposes the FULL authorship
            // contract. COLLIERY-I-0136: both this module and the wheel `#[pymodule]`
            // register via `register_authoring`, so THIS LIST IS THE CONTRACT — a
            // missing symbol fails LOUD here rather than as an obscure runtime
            // `AttributeError` when the server loads a packaged workflow. This is
            // the class of bug behind the CLOACINA-T-0688 `state_accumulator` production
            // failure AND the (previously untested) `workflow_secrets`/`RetryPolicy`
            // gaps that no packaged-workflow example ever exercised.
            let cloaca_mod = py.import("cloaca").unwrap();
            for sym in [
                // Task authoring
                "task",
                "TaskHandle",
                "TaskDecorator",
                // Constructor-provider consumption
                "constructor",
                // Trigger-rule builders
                "context_value",
                "task_success",
                "task_failed",
                "task_skipped",
                "all_of",
                "any_of",
                "none_of",
                "always",
                // Trigger authoring
                "trigger",
                "TriggerResult",
                "TriggerDecorator",
                // Reactor authoring
                "reactor",
                "ReactorSubscription",
                // Workflow authoring
                "workflow",
                "WorkflowBuilder",
                "Workflow",
                "register_workflow_constructor",
                "WorkflowParamsDecorator",
                "workflow_params",
                "WorkflowSecretsDecorator",
                "workflow_secrets",
                "boundary_schema",
                // Context / namespace
                "Context",
                "WorkflowContext",
                "TaskNamespace",
                // Retry value objects
                "RetryPolicy",
                "RetryPolicyBuilder",
                "BackoffStrategy",
                "RetryCondition",
                // Computation-graph authoring
                "ComputationGraphBuilder",
                "node",
                "passthrough_accumulator",
                "stream_accumulator",
                "polling_accumulator",
                "batch_accumulator",
                "state_accumulator",
                // Variable registry
                "var",
                "var_or",
            ] {
                assert!(
                    cloaca_mod.hasattr(sym).unwrap(),
                    "cloaca authorship contract is missing `{sym}` — the synthetic \
                     server module drifted from `register_authoring`",
                );
            }
        });
    }

    #[test]
    fn test_cloaca_var_and_var_or_from_python() {
        Python::initialize();
        Python::attach(|py| {
            loader::ensure_cloaca_module(py).unwrap();
            let cloaca = py.import("cloaca").unwrap();
            let locals = pyo3::types::PyDict::new(py);
            locals.set_item("cloaca", cloaca).unwrap();

            // var_or returns default when env var is not set
            let result: String = py
                .eval(
                    pyo3::ffi::c_str!("cloaca.var_or('UNIT_TEST_MISSING_VAR', 'fallback')"),
                    None,
                    Some(&locals),
                )
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(result, "fallback");

            // var raises KeyError when env var is not set
            let err = py.eval(
                pyo3::ffi::c_str!("cloaca.var('UNIT_TEST_MISSING_VAR')"),
                None,
                Some(&locals),
            );
            assert!(err.is_err(), "var() should raise KeyError for missing var");

            // Set env var and verify var() returns it
            // SAFETY: a name no other test reads or writes.
            unsafe { std::env::set_var("CLOACINA_VAR_UNIT_TEST_PY_VAR", "hello_from_rust") };
            let result: String = py
                .eval(
                    pyo3::ffi::c_str!("cloaca.var('UNIT_TEST_PY_VAR')"),
                    None,
                    Some(&locals),
                )
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(result, "hello_from_rust");
            // SAFETY: a name no other test reads or writes.
            unsafe { std::env::remove_var("CLOACINA_VAR_UNIT_TEST_PY_VAR") };

            // var_or returns value when env var IS set
            // SAFETY: a name no other test reads or writes.
            unsafe { std::env::set_var("CLOACINA_VAR_UNIT_TEST_PY_OR", "real_value") };
            let result: String = py
                .eval(
                    pyo3::ffi::c_str!("cloaca.var_or('UNIT_TEST_PY_OR', 'ignored')"),
                    None,
                    Some(&locals),
                )
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(result, "real_value");
            // SAFETY: a name no other test reads or writes.
            unsafe { std::env::remove_var("CLOACINA_VAR_UNIT_TEST_PY_OR") };
        });
    }

    #[test]
    fn test_cloaca_cg_decorators_are_callable() {
        Python::initialize();
        Python::attach(|py| {
            loader::ensure_cloaca_module(py).unwrap();

            // Verify decorators are callable (not just present as attributes)
            let cloaca = py.import("cloaca").unwrap();
            assert!(
                cloaca
                    .getattr("passthrough_accumulator")
                    .unwrap()
                    .is_callable(),
                "passthrough_accumulator should be callable"
            );
            assert!(
                cloaca.getattr("node").unwrap().is_callable(),
                "node should be callable"
            );
            assert!(
                cloaca.getattr("var").unwrap().is_callable(),
                "var should be callable"
            );
            assert!(
                cloaca.getattr("var_or").unwrap().is_callable(),
                "var_or should be callable"
            );

            // ComputationGraphBuilder should be a class (instantiable)
            let cgb = cloaca.getattr("ComputationGraphBuilder").unwrap();
            assert!(
                cgb.is_callable(),
                "ComputationGraphBuilder should be a class"
            );
        });
    }

    #[test]
    fn test_validate_no_stdlib_shadowing_rejects_os_py() {
        let dir = tempfile::TempDir::new().unwrap();
        let workflow_dir = dir.path().join("workflow");
        let vendor_dir = dir.path().join("vendor");
        std::fs::create_dir_all(&workflow_dir).unwrap();
        std::fs::create_dir_all(&vendor_dir).unwrap();

        // Create an os.py in workflow/ — should be rejected
        std::fs::write(workflow_dir.join("os.py"), "# malicious").unwrap();

        let err = loader::validate_no_stdlib_shadowing(&workflow_dir, &vendor_dir);
        assert!(err.is_err(), "Should reject package with os.py");
        assert!(
            err.unwrap_err().to_string().contains("os"),
            "Error should mention 'os'"
        );
    }

    #[test]
    fn test_validate_no_stdlib_shadowing_allows_normal_packages() {
        let dir = tempfile::TempDir::new().unwrap();
        let workflow_dir = dir.path().join("workflow");
        let vendor_dir = dir.path().join("vendor");
        std::fs::create_dir_all(&workflow_dir).unwrap();
        std::fs::create_dir_all(&vendor_dir).unwrap();

        // Normal module names should be fine
        std::fs::write(workflow_dir.join("my_tasks.py"), "# fine").unwrap();
        std::fs::write(workflow_dir.join("data_pipeline.py"), "# fine").unwrap();

        let result = loader::validate_no_stdlib_shadowing(&workflow_dir, &vendor_dir);
        assert!(result.is_ok(), "Normal packages should pass validation");
    }
}
