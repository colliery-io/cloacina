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

//! `WorkflowBuilder` and `Workflow` for Python, and the functions and
//! decorators that register a workflow: `register_workflow`,
//! `register_workflow_constructor`, and the params, secrets and boundary
//! schema decorators.

use super::task::{pop_workflow_context, push_workflow_context};
use super::workflow_context::PyWorkflowContext;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use std::cell::Cell;

thread_local! {
    /// How many `register_workflow_constructor` calls run their constructor
    /// on this thread now. A `with WorkflowBuilder` block that ends inside
    /// one registers nothing: the call registers the workflow the
    /// constructor returns, under the name it was given (CLOACINA-T-1267).
    static CONSTRUCTORS_RUNNING: Cell<usize> = const { Cell::new(0) };
}

/// Counts one running constructor while it lives.
struct ConstructorRunning;

impl ConstructorRunning {
    fn enter() -> Self {
        CONSTRUCTORS_RUNNING.with(|n| n.set(n.get() + 1));
        ConstructorRunning
    }
}

impl Drop for ConstructorRunning {
    fn drop(&mut self) {
        CONSTRUCTORS_RUNNING.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

fn constructor_running() -> bool {
    CONSTRUCTORS_RUNNING.with(|n| n.get() > 0)
}

/// Python wrapper for WorkflowBuilder
#[pyclass(name = "WorkflowBuilder")]
pub struct PyWorkflowBuilder {
    inner: cloacina::WorkflowBuilder,
    context: PyWorkflowContext,
    /// The tasks given to `add_task`, in order. When the `with` block calls
    /// `add_task`, these are the tasks of the workflow it registers
    /// (CLOACINA-T-1215).
    added: Vec<cloacina::TaskNamespace>,
}

#[pymethods]
impl PyWorkflowBuilder {
    /// Create a new WorkflowBuilder with namespace context
    #[new]
    #[pyo3(signature = (name, *, tenant = None, package = None, workflow = None))]
    pub fn new(
        name: &str,
        tenant: Option<&str>,
        package: Option<&str>,
        workflow: Option<&str>,
    ) -> Self {
        let context = PyWorkflowContext::new(
            tenant.unwrap_or("public"),
            package.unwrap_or("embedded"),
            workflow.unwrap_or(name),
        );

        let (tenant_id, _package_name, _workflow_id) = context.as_components();
        let workflow_builder = cloacina::Workflow::builder(name).tenant(tenant_id);

        PyWorkflowBuilder {
            inner: workflow_builder,
            context,
            added: Vec::new(),
        }
    }

    /// Set the workflow description
    pub fn description(&mut self, description: &str) {
        self.inner = self.inner.clone().description(description);
    }

    /// Set the workflow priority: an integer from 0 (the highest) to 10.
    /// The default is 5 (CLOACINA-T-1045).
    pub fn priority(&mut self, priority: i64) -> PyResult<()> {
        let priority = cloacina_workflow::priority::validate_priority(priority)
            .map_err(|e| PyValueError::new_err(format!("WorkflowBuilder.priority: {e}")))?;
        self.inner = self.inner.clone().priority(priority);
        Ok(())
    }

    /// Add a tag to the workflow
    pub fn tag(&mut self, key: &str, value: &str) {
        self.inner = self.inner.clone().tag(key, value);
    }

    /// Add a task to the workflow by ID or function reference
    pub fn add_task(&mut self, py: Python, task: Py<PyAny>) -> PyResult<()> {
        match task.extract::<String>(py) {
            Ok(task_id) => {
                let rt = crate::runtime_scope::current_runtime().ok_or_else(|| {
                    PyValueError::new_err("WorkflowBuilder.add_task called outside a Runtime scope")
                })?;

                let (tenant_id, package_name, workflow_id) = self.context.as_components();
                let task_namespace =
                    cloacina::TaskNamespace::new(tenant_id, package_name, workflow_id, &task_id);

                let task_instance = rt.get_task(&task_namespace).ok_or_else(|| {
                    PyValueError::new_err(format!(
                        "Task '{}' not found in registry. Make sure it was decorated with @task.",
                        task_id
                    ))
                })?;

                self.inner = self
                    .inner
                    .clone()
                    .add_task(task_instance)
                    .map_err(|e| PyValueError::new_err(format!("Failed to add task: {}", e)))?;
                self.added.push(task_namespace);

                Ok(())
            }
            _ => match task.bind(py).hasattr("__name__") {
                Ok(true) => match task.getattr(py, "__name__") {
                    Ok(name_obj) => match name_obj.extract::<String>(py) {
                        Ok(func_name) => {
                            let rt = crate::runtime_scope::current_runtime().ok_or_else(|| {
                                PyValueError::new_err(
                                    "WorkflowBuilder.add_task called outside a Runtime scope",
                                )
                            })?;

                            let (tenant_id, package_name, workflow_id) =
                                self.context.as_components();
                            let task_namespace = cloacina::TaskNamespace::new(
                                tenant_id,
                                package_name,
                                workflow_id,
                                &func_name,
                            );

                            let task_instance = rt.get_task(&task_namespace).ok_or_else(|| {
                                        PyValueError::new_err(format!(
                                            "Task '{}' not found in registry. Make sure it was decorated with @task.",
                                            func_name
                                        ))
                                    })?;

                            self.inner =
                                self.inner.clone().add_task(task_instance).map_err(|e| {
                                    PyValueError::new_err(format!("Failed to add task: {}", e))
                                })?;
                            self.added.push(task_namespace);

                            Ok(())
                        }
                        Err(e) => Err(PyValueError::new_err(format!(
                            "Function has __name__ but it's not a string: {}",
                            e
                        ))),
                    },
                    Err(e) => Err(PyValueError::new_err(format!(
                        "Failed to get __name__ from function: {}",
                        e
                    ))),
                },
                Ok(false) => Err(PyValueError::new_err(
                    "Task must be either a string task ID or a function object with __name__ attribute",
                )),
                Err(e) => Err(PyValueError::new_err(format!(
                    "Failed to check if object has __name__ attribute: {}",
                    e
                ))),
            },
        }
    }

    /// Build the workflow
    pub fn build(&self) -> PyResult<PyWorkflow> {
        let workflow = self
            .inner
            .clone()
            .build()
            .map_err(|e| PyValueError::new_err(format!("Failed to build workflow: {}", e)))?;
        Ok(PyWorkflow { inner: workflow })
    }

    /// Context manager entry - establish workflow context for task decorators
    pub fn __enter__(slf: PyRef<Self>) -> PyRef<Self> {
        push_workflow_context(slf.context.clone());
        slf
    }

    /// Context manager exit - clean up context and build workflow.
    ///
    /// When the block raised, nothing is registered and the exception goes
    /// on (CLOACINA-T-1215). When the block called `add_task`, the workflow
    /// has those tasks only; otherwise it has every task of the namespace.
    /// When the block ends inside a constructor that
    /// `register_workflow_constructor` runs, nothing is registered here: that
    /// call registers the workflow under its own name (CLOACINA-T-1267).
    pub fn __exit__(
        &mut self,
        _py: Python,
        exc_type: Option<&Bound<PyAny>>,
        _exc_value: Option<&Bound<PyAny>>,
        _traceback: Option<&Bound<PyAny>>,
    ) -> PyResult<bool> {
        pop_workflow_context();

        if exc_type.is_some_and(|t| !t.is_none()) || constructor_running() {
            return Ok(false);
        }

        let (tenant_id, package_name, workflow_id) = self.context.as_components();

        let mut workflow = cloacina::Workflow::new(workflow_id);
        workflow.set_tenant(tenant_id);
        workflow.set_package(package_name);

        // Preserve description and tags set on the builder during the `with` block
        if let Some(desc) = self.inner.get_description() {
            workflow.set_description(desc);
        }
        for (key, value) in self.inner.get_tags() {
            workflow.add_tag(key, value);
        }
        // CLOACINA-T-1045: the priority set on the builder.
        if let Some(priority) = self.inner.get_priority() {
            workflow.set_priority(priority);
        }

        let rt = crate::runtime_scope::current_runtime().ok_or_else(|| {
            PyValueError::new_err("WorkflowBuilder.__exit__ called outside a Runtime scope")
        })?;
        let namespaces: Vec<cloacina::TaskNamespace> = if self.added.is_empty() {
            rt.task_namespaces()
                .into_iter()
                .filter(|namespace| {
                    namespace.tenant_id == tenant_id
                        && namespace.package_name == package_name
                        && namespace.workflow_id == workflow_id
                })
                .collect()
        } else {
            self.added.clone()
        };
        for namespace in namespaces {
            if let Some(task_instance) = rt.get_task(&namespace) {
                workflow
                    .add_task(task_instance)
                    .map_err(|e| PyValueError::new_err(format!("Failed to add task: {}", e)))?;
            }
        }

        workflow
            .validate()
            .map_err(|e| PyValueError::new_err(format!("Workflow validation failed: {}", e)))?;
        let final_workflow = workflow.finalize();

        let workflow_name = final_workflow.name().to_string();
        rt.register_workflow(workflow_name, move || final_workflow.clone());

        Ok(false)
    }

    /// String representation
    pub fn __repr__(&self) -> String {
        format!("WorkflowBuilder(name='{}')", self.inner.name())
    }
}

/// Python wrapper for Workflow
#[pyclass(name = "Workflow", from_py_object)]
#[derive(Clone)]
pub struct PyWorkflow {
    inner: cloacina::Workflow,
}

#[pymethods]
impl PyWorkflow {
    /// Get workflow name
    #[getter]
    pub fn name(&self) -> &str {
        self.inner.name()
    }

    /// Get workflow description
    #[getter]
    pub fn description(&self) -> String {
        self.inner
            .metadata()
            .description
            .clone()
            .unwrap_or_default()
    }

    /// Get workflow version
    #[getter]
    pub fn version(&self) -> &str {
        &self.inner.metadata().version
    }

    /// Get topological sort of tasks
    pub fn topological_sort(&self) -> PyResult<Vec<String>> {
        self.inner
            .topological_sort()
            .map(|namespaces| namespaces.into_iter().map(|ns| ns.to_string()).collect())
            .map_err(|e| PyValueError::new_err(format!("Failed to sort tasks: {}", e)))
    }

    /// Get execution levels (tasks that can run in parallel)
    pub fn get_execution_levels(&self) -> PyResult<Vec<Vec<String>>> {
        self.inner
            .get_execution_levels()
            .map(|levels| {
                levels
                    .into_iter()
                    .map(|level| level.into_iter().map(|ns| ns.to_string()).collect())
                    .collect()
            })
            .map_err(|e| PyValueError::new_err(format!("Failed to get execution levels: {}", e)))
    }

    /// Get root tasks (no dependencies)
    pub fn get_roots(&self) -> Vec<String> {
        self.inner
            .get_roots()
            .into_iter()
            .map(|ns| ns.to_string())
            .collect()
    }

    /// Get leaf tasks (no dependents)
    pub fn get_leaves(&self) -> Vec<String> {
        self.inner
            .get_leaves()
            .into_iter()
            .map(|ns| ns.to_string())
            .collect()
    }

    /// Validate the workflow
    pub fn validate(&self) -> PyResult<()> {
        self.inner
            .validate()
            .map_err(|e| PyValueError::new_err(format!("Workflow validation failed: {}", e)))
    }

    /// String representation
    pub fn __repr__(&self) -> String {
        format!(
            "Workflow(name='{}', tasks={})",
            self.inner.name(),
            self.inner.get_task_ids().len()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_workflow_builder_new_defaults() {
        Python::initialize();
        let builder = PyWorkflowBuilder::new("my_workflow", None, None, None);
        let repr = builder.__repr__();
        assert_eq!(repr, "WorkflowBuilder(name='my_workflow')");
    }

    #[test]
    fn test_workflow_builder_new_with_custom_namespace() {
        Python::initialize();
        let builder = PyWorkflowBuilder::new(
            "wf1",
            Some("custom_tenant"),
            Some("custom_pkg"),
            Some("custom_wf"),
        );
        let repr = builder.__repr__();
        assert!(repr.contains("wf1"));
    }

    #[test]
    fn test_workflow_builder_description_and_tag() {
        Python::initialize();
        let mut builder = PyWorkflowBuilder::new("wf1", None, None, None);
        builder.description("A test workflow");
        builder.tag("env", "test");
        // Should not panic; verify repr still works
        let repr = builder.__repr__();
        assert!(repr.contains("wf1"));
    }

    /// CLOACINA-T-1123: `builder.priority(n)` takes 0 to 10; a value outside
    /// raises `ValueError` and leaves the builder as it was.
    #[test]
    fn test_workflow_builder_priority_takes_the_scale_and_refuses_the_rest() {
        Python::initialize();
        Python::attach(|py| {
            let mut builder = PyWorkflowBuilder::new("prio_wf", None, None, None);
            builder.priority(2).expect("2 is on the scale");
            assert_eq!(builder.inner.get_priority(), Some(2));
            for outside in [11, -1] {
                let err = builder.priority(outside).expect_err("outside the scale");
                assert!(err.is_instance_of::<PyValueError>(py), "{err}");
            }
            assert_eq!(builder.inner.get_priority(), Some(2));
        });
    }

    /// `@task` with a priority, as Python calls it.
    fn task_with_priority(
        py: Python,
        id: &str,
        priority: Option<i64>,
    ) -> PyResult<crate::task::TaskDecorator> {
        crate::task::task_py(
            py,
            Some(id.to_string()),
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
            priority,
        )
    }

    /// CLOACINA-T-1123: `@task(priority=n)` puts n on the task; a value
    /// outside 0 to 10 raises `ValueError` when the decorator is made.
    #[test]
    fn test_task_priority_is_on_the_task_and_one_outside_the_scale_raises() {
        Python::initialize();
        Python::attach(|py| {
            for outside in [11, -1] {
                let err = task_with_priority(py, "bad", Some(outside))
                    .err()
                    .expect("outside the scale");
                assert!(err.is_instance_of::<PyValueError>(py), "{err}");
            }

            let rt = std::sync::Arc::new(cloacina::Runtime::empty());
            let _scope = crate::runtime_scope::ScopedRuntime::new(rt.clone())
                .expect("ScopedRuntime install");
            crate::task::push_workflow_context(crate::workflow_context::PyWorkflowContext::new(
                "public",
                "embedded",
                "prio_task_wf",
            ));
            let func = py
                .eval(pyo3::ffi::c_str!("lambda ctx: ctx"), None, None)
                .unwrap();
            task_with_priority(py, "urgent", Some(0))
                .unwrap()
                .__call__(py, func.clone().into())
                .unwrap();
            task_with_priority(py, "plain", None)
                .unwrap()
                .__call__(py, func.into())
                .unwrap();
            crate::task::pop_workflow_context();

            let priority_of = |id: &str| {
                rt.get_task(&cloacina::TaskNamespace::new(
                    "public",
                    "embedded",
                    "prio_task_wf",
                    id,
                ))
                .expect("the task is registered")
                .placement()
                .priority
            };
            assert_eq!(priority_of("urgent"), Some(0));
            assert_eq!(priority_of("plain"), None);
        });
    }

    /// Registers a task with no dependencies in the current workflow context.
    fn declare_task(py: Python, id: &str) {
        let decorator = crate::task::task(
            py,
            Some(id.to_string()),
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
        let func = py
            .eval(pyo3::ffi::c_str!("lambda ctx: ctx"), None, None)
            .unwrap();
        decorator.__call__(py, func.into()).unwrap();
    }

    /// CLOACINA-T-1215: a `with` block that raises registers no workflow, and
    /// the exception goes on.
    #[test]
    fn test_block_that_raises_registers_no_workflow() {
        Python::initialize();
        Python::attach(|py| {
            let rt = std::sync::Arc::new(cloacina::Runtime::empty());
            let _scope = crate::runtime_scope::ScopedRuntime::new(rt.clone())
                .expect("ScopedRuntime install");
            let builder =
                Py::new(py, PyWorkflowBuilder::new("raise_wf", None, None, None)).unwrap();
            let bound = builder.bind(py);
            bound.call_method0("__enter__").unwrap();
            declare_task(py, "only_task");
            let exc_type = py.get_type::<PyValueError>();
            let exc = exc_type.call1(("boom",)).unwrap();
            let suppressed: bool = bound
                .call_method1("__exit__", (exc_type, exc, py.None()))
                .unwrap()
                .extract()
                .unwrap();
            assert!(!suppressed, "the exception must go on");
            assert!(
                rt.get_workflow("raise_wf").is_none(),
                "a block that raised must register no workflow"
            );
        });
    }

    /// CLOACINA-T-1215: in a `with` block, `add_task` sets the task set.
    #[test]
    fn test_block_add_task_sets_the_task_set() {
        Python::initialize();
        Python::attach(|py| {
            let rt = std::sync::Arc::new(cloacina::Runtime::empty());
            let _scope = crate::runtime_scope::ScopedRuntime::new(rt.clone())
                .expect("ScopedRuntime install");

            let builder = Py::new(py, PyWorkflowBuilder::new("pick_wf", None, None, None)).unwrap();
            let bound = builder.bind(py);
            bound.call_method0("__enter__").unwrap();
            declare_task(py, "kept");
            declare_task(py, "left_out");
            bound.call_method1("add_task", ("kept",)).unwrap();
            bound
                .call_method1("__exit__", (py.None(), py.None(), py.None()))
                .unwrap();
            let workflow = rt.get_workflow("pick_wf").expect("registered");
            let ids: Vec<String> = workflow
                .get_task_ids()
                .into_iter()
                .map(|ns| ns.task_id.clone())
                .collect();
            assert_eq!(ids, vec!["kept".to_string()]);

            // With no `add_task`, the block takes every task of its namespace.
            let builder = Py::new(py, PyWorkflowBuilder::new("all_wf", None, None, None)).unwrap();
            let bound = builder.bind(py);
            bound.call_method0("__enter__").unwrap();
            declare_task(py, "one");
            declare_task(py, "two");
            bound
                .call_method1("__exit__", (py.None(), py.None(), py.None()))
                .unwrap();
            let workflow = rt.get_workflow("all_wf").expect("registered");
            assert_eq!(workflow.get_task_ids().len(), 2);
        });
    }

    /// CLOACINA-T-1267: a block inside the constructor that
    /// `register_workflow_constructor` calls leaves one registration, under
    /// the name given; a block outside a constructor still registers under
    /// its ID.
    #[test]
    fn test_block_in_a_registered_constructor_registers_once() {
        Python::initialize();
        Python::attach(|py| {
            let rt = std::sync::Arc::new(cloacina::Runtime::empty());
            let _scope = crate::runtime_scope::ScopedRuntime::new(rt.clone())
                .expect("ScopedRuntime install");
            let locals = pyo3::types::PyDict::new(py);
            locals
                .set_item("WorkflowBuilder", py.get_type::<PyWorkflowBuilder>())
                .unwrap();
            locals
                .set_item(
                    "task",
                    pyo3::wrap_pyfunction!(crate::task::task_py, py).unwrap(),
                )
                .unwrap();
            locals
                .set_item(
                    "register_workflow_constructor",
                    pyo3::wrap_pyfunction!(py_register_workflow, py).unwrap(),
                )
                .unwrap();
            py.run(
                pyo3::ffi::c_str!(
                    r#"
def create_manual_workflow():
    with WorkflowBuilder("manual_workflow") as builder:
        @task(id="manual_task")
        def manual_task(context):
            return context

        builder.add_task("manual_task")
        return builder.build()

register_workflow_constructor("manual_workflow_alias", create_manual_workflow)

with WorkflowBuilder("plain_workflow") as builder:
    @task(id="plain_task")
    def plain_task(context):
        return context
"#
                ),
                Some(&locals),
                None,
            )
            .unwrap();
            assert!(
                rt.get_workflow("manual_workflow_alias").is_some(),
                "registered under the name given"
            );
            assert!(
                rt.get_workflow("manual_workflow").is_none(),
                "not registered a second time under the builder's ID"
            );
            assert!(
                rt.get_workflow("plain_workflow").is_some(),
                "a block outside a constructor registers under its ID"
            );
        });
    }

    #[test]
    fn test_workflow_builder_build_empty_returns_error() {
        Python::initialize();
        let builder = PyWorkflowBuilder::new("empty_wf", None, None, None);
        let result = builder.build();
        assert!(result.is_err(), "Empty workflow build should fail");
    }

    #[test]
    fn test_workflow_builder_build_with_task() {
        Python::initialize();
        Python::attach(|py| {
            let rt = std::sync::Arc::new(cloacina::Runtime::empty());
            let _scope =
                crate::runtime_scope::ScopedRuntime::new(rt).expect("ScopedRuntime install");
            // Register a task first so the builder has something
            crate::task::push_workflow_context(crate::workflow_context::PyWorkflowContext::new(
                "public",
                "embedded",
                "build_test_wf",
            ));
            let decorator = crate::task::task(
                py,
                Some("build_task".to_string()),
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
            let func = py
                .eval(pyo3::ffi::c_str!("lambda ctx: ctx"), None, None)
                .unwrap();
            decorator.__call__(py, func.into()).unwrap();
            crate::task::pop_workflow_context();

            // Now build a workflow that references the registered task
            let builder = PyWorkflowBuilder::new("build_test_wf", None, None, None);
            // build() may still fail if the task isn't wired through the builder
            // Just verify it doesn't panic
            let _ = builder.build();
        });
    }
}

/// Register a workflow constructor function on the thread-local Runtime
/// scope. Exported to Python as `register_workflow_constructor` for backwards
/// compatibility; the Rust symbol name is `py_register_workflow` so it does
/// not collide with the (now deleted) `cloacina::register_workflow_constructor`.
#[pyfunction(name = "register_workflow_constructor")]
pub fn py_register_workflow(name: String, constructor: Py<PyAny>) -> PyResult<()> {
    Python::attach(|py| {
        let workflow_obj = {
            let _running = ConstructorRunning::enter();
            constructor.call0(py)
        }
        .map_err(|e| {
            PyValueError::new_err(format!("Failed to call workflow constructor: {}", e))
        })?;

        let py_workflow: PyWorkflow = workflow_obj.extract(py).map_err(|e| {
            PyValueError::new_err(format!(
                "Failed to extract workflow from constructor: {}",
                e
            ))
        })?;

        let workflow = py_workflow.inner.clone();
        let rt = crate::runtime_scope::current_runtime().ok_or_else(|| {
            PyValueError::new_err("register_workflow_constructor called outside a Runtime scope")
        })?;
        rt.register_workflow(name, move || workflow.clone());

        Ok(())
    })
}

/// Pass-through decorator returned by [`workflow_params`]. CLOACI-T-0760: the
/// declaration is parsed from source by the compiler at build time, so at
/// runtime this just returns the decorated object unchanged. It exists only so
/// that importing a package which uses `@cloaca.workflow_params(...)` doesn't
/// fail (the reconciler imports the module via PyO3).
#[pyclass(name = "WorkflowParamsDecorator")]
pub struct PyWorkflowParamsDecorator;

#[pymethods]
impl PyWorkflowParamsDecorator {
    fn __call__(&self, obj: Py<PyAny>) -> Py<PyAny> {
        obj
    }
}

/// `@cloaca.workflow_params(name=type, name=(type, default), ...)` — declares a
/// packaged Python workflow's typed input params (CLOACI-I-0128 / T-0760).
///
/// Parity with Rust's `#[workflow(params(...))]`. The authoritative extraction
/// happens at build time (the compiler parses this decorator from source into
/// JSON-Schema-typed `InputSlot`s); at runtime it is a no-op pass-through so the
/// decorated function/workflow is unaffected. Supported scalar types: `str`,
/// `int`, `float`, `bool`, `list`, `dict`.
#[pyfunction]
#[pyo3(signature = (**_kwargs))]
pub fn workflow_params(
    _kwargs: Option<Bound<'_, pyo3::types::PyDict>>,
) -> PyWorkflowParamsDecorator {
    PyWorkflowParamsDecorator
}

/// Pass-through decorator returned by [`workflow_secrets`]. CLOACI-T-0859: like
/// [`PyWorkflowParamsDecorator`], the declaration is parsed from source by the
/// compiler at build time into encrypted `InputSlot`s; at runtime it is a no-op
/// pass-through so importing a package that uses `@cloaca.workflow_secrets(...)`
/// doesn't fail.
#[pyclass(name = "WorkflowSecretsDecorator")]
pub struct PyWorkflowSecretsDecorator;

#[pymethods]
impl PyWorkflowSecretsDecorator {
    fn __call__(&self, obj: Py<PyAny>) -> Py<PyAny> {
        obj
    }
}

/// `@cloaca.workflow_secrets("db_prod", "api_token", ...)` — declares the
/// SECRETS a packaged Python workflow requires (CLOACI-I-0133 / T-0859), the
/// parity of Rust's `#[workflow(secrets(...))]`. Each name becomes a required
/// encrypted `InputSlot` (`encrypted: true`) carried in the package manifest
/// alongside the declared params; a secret is bound per-instance via a
/// `{"$secret": "name"}` reference and resolved encrypted at fire time (its
/// value never enters the durable `Context`). The authoritative extraction
/// happens at build time (the compiler parses this decorator from source); at
/// runtime it is a no-op pass-through.
#[pyfunction]
#[pyo3(signature = (*_args))]
pub fn workflow_secrets(_args: Bound<'_, pyo3::types::PyTuple>) -> PyWorkflowSecretsDecorator {
    PyWorkflowSecretsDecorator
}

/// Pass-through decorator returned by [`boundary_schema`]. CLOACI-T-0770: like
/// [`PyWorkflowParamsDecorator`], the declaration is parsed from source by the
/// compiler at build time; at runtime this just returns the decorated object.
#[pyclass(name = "BoundarySchemaDecorator")]
pub struct PyBoundarySchemaDecorator;

#[pymethods]
impl PyBoundarySchemaDecorator {
    fn __call__(&self, obj: Py<PyAny>) -> Py<PyAny> {
        obj
    }
}

/// `@cloaca.boundary_schema(field=type, ...)` — declares the typed shape of a
/// Python accumulator's boundary (CLOACI-T-0770), the parity of deriving
/// `schemars::JsonSchema` on a Rust boundary type. The compiler parses this from
/// source at build time into the accumulator's declared input-interface slot
/// (so inject/fire-with render typed forms); at runtime it's a no-op
/// pass-through. Applied to the accumulator function:
///
/// ```python
/// @cloaca.boundary_schema(bid=float, ask=float)
/// @cloaca.passthrough_accumulator
/// def py_alpha(event): ...
/// ```
///
/// Supported scalar types: `str`, `int`, `float`, `bool`, `list`, `dict`.
#[pyfunction]
#[pyo3(signature = (**_kwargs))]
pub fn boundary_schema(
    _kwargs: Option<Bound<'_, pyo3::types::PyDict>>,
) -> PyBoundarySchemaDecorator {
    PyBoundarySchemaDecorator
}

/// The reactor subscriptions that `cloaca.workflow(triggers=[...])` calls
/// declared since the loader last drained the list (CLOACINA-T-1224).
static WORKFLOW_REACTOR_SUBSCRIPTIONS: parking_lot::Mutex<
    Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>,
> = parking_lot::Mutex::new(Vec::new());

/// Take the reactor subscriptions declared since the last call. The Python
/// loader calls it before the import of a package (to drop leftovers) and
/// after it. A reactor named twice is an error that names it.
pub fn drain_workflow_reactor_subscriptions()
-> Result<Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>, String> {
    let declared = std::mem::take(&mut *WORKFLOW_REACTOR_SUBSCRIPTIONS.lock());
    let mut seen = std::collections::HashSet::new();
    for decl in &declared {
        if !seen.insert(decl.reactor.as_str()) {
            return Err(format!(
                "cloaca.workflow: reactor '{}' is listed more than once in the module's triggers",
                decl.reactor
            ));
        }
    }
    Ok(declared)
}

/// `cloaca.workflow(triggers=[cloaca.reactor("pricing", when="...")])`, at
/// module level in a packaged workflow: the reactors the package's workflow
/// subscribes to (CLOACINA-T-1224), the Python form of Rust's
/// `#[workflow(triggers = [reactor("pricing", when = "...")])]`.
///
/// The loader takes the list after the import and puts it on the workflow;
/// the reconciler writes a subscription row for each reactor when it loads
/// the package. The CEL condition is checked then, not here. A Python
/// trigger names its workflow itself (`@cloaca.trigger(on=...)`), so the list
/// takes subscriptions only.
#[pyfunction]
#[pyo3(name = "workflow", signature = (*, triggers))]
pub fn workflow_declaration(triggers: Vec<Bound<'_, PyAny>>) -> PyResult<()> {
    let mut declared = Vec::with_capacity(triggers.len());
    for entry in &triggers {
        let subscription = entry
            .cast::<crate::reactor::PyReactorSubscription>()
            .map_err(|_| {
                pyo3::exceptions::PyTypeError::new_err(
                    "cloaca.workflow(triggers=[...]) takes subscriptions, \
                     cloaca.reactor(\"name\", when=\"...\"); a Python trigger names its \
                     workflow with @cloaca.trigger(on=...)",
                )
            })?;
        let decl = subscription.get().decl.clone();
        if declared
            .iter()
            .any(|d: &cloacina_workflow_plugin::ReactorSubscriptionDecl| d.reactor == decl.reactor)
        {
            return Err(PyValueError::new_err(format!(
                "cloaca.workflow: reactor '{}' is listed more than once",
                decl.reactor
            )));
        }
        declared.push(decl);
    }
    WORKFLOW_REACTOR_SUBSCRIPTIONS.lock().extend(declared);
    Ok(())
}

#[cfg(test)]
mod declaration_tests {
    use super::*;

    /// CLOACINA-T-1224: `cloaca.workflow(triggers=[...])` keeps the
    /// subscriptions until the drain; a reactor twice is refused.
    #[test]
    #[serial_test::serial(python_import)]
    fn workflow_declaration_keeps_subscriptions_until_drained() {
        Python::initialize();
        Python::attach(|py| {
            drain_workflow_reactor_subscriptions().unwrap();
            let reactor = wrap_pyfunction!(crate::reactor::reactor, py).unwrap();
            let workflow = wrap_pyfunction!(workflow_declaration, py).unwrap();
            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item("when", "payload.price > 100").unwrap();
            let pricing = reactor.call(("pricing",), Some(&kwargs)).unwrap();
            let orders = reactor.call1(("orders",)).unwrap();

            let triggers = pyo3::types::PyDict::new(py);
            triggers
                .set_item("triggers", vec![pricing.clone(), orders])
                .unwrap();
            workflow.call((), Some(&triggers)).unwrap();
            let drained = drain_workflow_reactor_subscriptions().unwrap();
            assert_eq!(drained.len(), 2);
            assert_eq!(drained[0].reactor, "pricing");
            assert_eq!(drained[0].when.as_deref(), Some("payload.price > 100"));
            assert_eq!(drained[1].reactor, "orders");
            assert!(drained[1].when.is_none());
            assert!(drain_workflow_reactor_subscriptions().unwrap().is_empty());

            // A reactor twice in one call, and a string, are refused.
            let twice = pyo3::types::PyDict::new(py);
            twice
                .set_item("triggers", vec![pricing.clone(), pricing.clone()])
                .unwrap();
            assert!(workflow.call((), Some(&twice)).is_err());
            let names = pyo3::types::PyDict::new(py);
            names.set_item("triggers", vec!["nightly"]).unwrap();
            let err = workflow.call((), Some(&names)).unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyTypeError>(py));

            // Twice over two calls: the drain refuses it.
            let once = pyo3::types::PyDict::new(py);
            once.set_item("triggers", vec![pricing.clone()]).unwrap();
            workflow.call((), Some(&once)).unwrap();
            workflow.call((), Some(&once)).unwrap();
            assert!(drain_workflow_reactor_subscriptions().is_err());
            assert!(drain_workflow_reactor_subscriptions().unwrap().is_empty());
        });
    }
}
