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

//! The `@task` decorator, and `PythonTaskWrapper`, which runs a Python
//! function as a `cloacina::Task`.
//!
//! The module also holds the stack of workflow contexts. A
//! `with WorkflowBuilder` block pushes a context, so that a decorated task
//! registers in the correct workflow. `TaskHandle` is for deferred tasks.

use super::workflow_context::PyWorkflowContext;
use async_trait::async_trait;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The Python wrapper of `TaskHandle`. It gives `defer_until`.
#[pyclass(name = "TaskHandle")]
pub struct PyTaskHandle {
    inner: Option<cloacina::TaskHandle>,
}

#[pymethods]
impl PyTaskHandle {
    /// Releases the concurrency slot while it polls an external condition.
    ///
    /// `condition` is a callable that gives a bool. The method calls it every
    /// `poll_interval_ms` milliseconds until it gives True.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the handle has no task handle, or when the Rust `defer_until`
    /// fails.
    #[pyo3(signature = (condition, poll_interval_ms = 1000))]
    pub fn defer_until(
        &mut self,
        py: Python,
        condition: Py<PyAny>,
        poll_interval_ms: u64,
    ) -> PyResult<()> {
        let handle = self
            .inner
            .as_mut()
            .ok_or_else(|| PyValueError::new_err("TaskHandle has already been consumed"))?;

        let poll_interval = Duration::from_millis(poll_interval_ms);

        // COLLIERY-I-0135: one GIL-safe async→sync bridge (was a hand-inlined
        // allow_threads + Handle::current().block_on).
        crate::gil::py_block_on(py, async {
            handle
                .defer_until(
                    move || {
                        let result = Python::attach(|py| match condition.call0(py) {
                            Ok(r) => r.extract::<bool>(py).unwrap_or(false),
                            Err(e) => {
                                eprintln!("[cloaca] defer_until condition error: {}", e);
                                false
                            }
                        });
                        async move { result }
                    },
                    poll_interval,
                )
                .await
        })
        .map_err(|e| PyValueError::new_err(format!("defer_until failed: {}", e)))
    }

    /// Gives True when the handle holds a concurrency slot now.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the handle has no task handle.
    pub fn is_slot_held(&self) -> PyResult<bool> {
        let handle = self
            .inner
            .as_ref()
            .ok_or_else(|| PyValueError::new_err("TaskHandle has already been consumed"))?;
        Ok(handle.is_slot_held())
    }
}

/// The workflow context in which a decorated task registers.
#[derive(Clone)]
pub struct WorkflowBuilderRef {
    /// The workflow context: the tenant, the package and the workflow of the task.
    pub context: PyWorkflowContext,
}

// ---------------------------------------------------------------------------
// Workflow context stack (CLOACINA-T-0919)
// ---------------------------------------------------------------------------
//
// This stack is the NAMESPACE SOURCE for `@task` / `@cloaca.constructor`: the
// tenant/package/workflow triple a decorator registers under. It used to be a
// process-global `Mutex<Vec<_>>`, which was only safe because the reconciler
// happens to serialize package loads — two concurrent imports would have
// interleaved pushes and silently mis-namespaced each other's tasks (a task
// landing in the wrong tenant, not an error).
//
// It is now thread-local, matching the registration TARGET seam
// (`runtime_scope::ScopedRuntime`), so a namespace can never leak across
// threads. Every producer/consumer is import-time and single-threaded
// (`WorkflowBuilder.__enter__`/`__exit__`, the loader's push around
// `py.import`, `TaskDecorator::__call__`, `constructor()`), so this is a
// tightening, not a behavior change — except that concurrent loads are now
// correct instead of accidentally correct.

/// The stack of one thread.
///
/// An import thread can stop inside a scope, for example when the CLOACINA-T-0919
/// timeout interrupts a hung import. The `Drop` impl then removes its pushes
/// from `ACTIVE_CONTEXT_PUSHES`. Without it, the count stays too high. Each
/// later "no context" error then reports a cross-thread problem that does not
/// exist.
struct ContextStack(RefCell<Vec<WorkflowBuilderRef>>);

impl Drop for ContextStack {
    fn drop(&mut self) {
        let remaining = self.0.borrow().len();
        if remaining > 0 {
            ACTIVE_CONTEXT_PUSHES.fetch_sub(remaining, Ordering::SeqCst);
        }
    }
}

thread_local! {
    static WORKFLOW_CONTEXT_STACK: ContextStack =
        const { ContextStack(RefCell::new(Vec::new())) };
}

/// The number of pushed contexts in the process, on all threads.
///
/// Its ONLY use: it changes the "no context on this thread" error into a
/// precise cross-thread error. Without it, the user gets the general "no
/// `WorkflowBuilder` block" message.
static ACTIVE_CONTEXT_PUSHES: AtomicUsize = AtomicUsize::new(0);

/// Pushes a workflow context on the stack of this THREAD, at the start of a
/// workflow scope.
///
/// The matching [`pop_workflow_context`] must run on the same thread. The
/// import of a decorated module always runs on one thread.
pub fn push_workflow_context(context: PyWorkflowContext) {
    ACTIVE_CONTEXT_PUSHES.fetch_add(1, Ordering::SeqCst);
    WORKFLOW_CONTEXT_STACK.with(|stack| stack.0.borrow_mut().push(WorkflowBuilderRef { context }));
}

/// Removes the top workflow context from the stack of this thread, at the
/// end of a workflow scope.
pub fn pop_workflow_context() -> Option<WorkflowBuilderRef> {
    let popped = WORKFLOW_CONTEXT_STACK.with(|stack| stack.0.borrow_mut().pop());
    if popped.is_some() {
        ACTIVE_CONTEXT_PUSHES.fetch_sub(1, Ordering::SeqCst);
    } else {
        // A pop with nothing to pop is either unbalanced `__exit__` handling
        // or a pop on the wrong thread. Neither is recoverable state, but it
        // is not worth aborting a load over — say so loudly instead.
        debug_assert!(
            false,
            "pop_workflow_context() on a thread with no workflow context — \
             unbalanced push/pop, or the pop ran on a different thread than \
             the push (CLOACI-T-0919)"
        );
        tracing::warn!(
            "pop_workflow_context() called with no context on this thread \
             (unbalanced push/pop, or cross-thread use)"
        );
    }
    popped
}

/// Gives the current workflow context. The task decorator uses it.
///
/// When this thread has no context, the function raises `ValueError`. When a
/// DIFFERENT thread has a context, the error says so. A process-wide stack
/// hid this misuse: it gave the namespace of the other thread.
///
/// # Errors
///
/// Returns a `ValueError` when this thread has no workflow context.
pub fn current_workflow_context() -> PyResult<PyWorkflowContext> {
    let local =
        WORKFLOW_CONTEXT_STACK.with(|stack| stack.0.borrow().last().map(|r| r.context.clone()));
    if let Some(context) = local {
        return Ok(context);
    }

    if ACTIVE_CONTEXT_PUSHES.load(Ordering::SeqCst) > 0 {
        // Deliberately a hard error in EVERY build rather than a
        // `debug_assert!` panic: this is reachable from user Python code
        // (a module that spawns a thread and decorates from it), and a
        // panic across the pyo3 boundary is strictly worse than a raised
        // exception. The debug assertion for genuine internal misuse lives
        // on the pop path, which user code cannot reach.
        tracing::error!(
            "cross-thread workflow-context use — a @task/constructor decorator ran on a \
             thread with no workflow context while another thread holds one (CLOACI-T-0919)"
        );
        return Err(PyValueError::new_err(
            "No workflow context on this thread, but one is active on a DIFFERENT thread. \
             The workflow context is thread-local: `@task`/`cloaca.constructor` must be \
             evaluated on the same thread that entered the WorkflowBuilder scope (i.e. at \
             module scope during import), never from a thread spawned by the module. \
             Registering from another thread would silently namespace the task under the \
             wrong tenant/package.",
        ));
    }

    Err(PyValueError::new_err(
        "No workflow context available. Tasks must be defined within a WorkflowBuilder context manager.",
    ))
}

/// The optional `invokes=` and `post_invocation=` of `@cloaca.task`.
///
/// With `invokes=`, the `execute()` of the task first runs the user function.
/// Then it calls the trigger-less computation graph with the task context.
/// It puts each terminal output into the context, under the name of its
/// terminal node. Last, it calls the optional `post_invocation` callback.
/// It is the Python form of the Rust
/// `#[task(invokes = computation_graph(...))]` (CLOACINA-T-0540 M3, M5).
pub struct CGInvocation {
    /// The trigger-less graph that the task invokes: the one that its module
    /// declared. A later import of the package registers a graph of the same
    /// name for its own tasks (CLOACINA-T-1639).
    pub graph: Arc<crate::computation_graph::PythonGraphExecutor>,
    /// The optional callback that runs after the graph.
    pub post_invocation: Option<Py<PyAny>>,
}

/// The Python task wrapper. It implements the Rust `Task` trait.
pub struct PythonTaskWrapper {
    /// The files of the package, for the imports of the functions
    /// (CLOACINA-T-1740).
    files: Option<Arc<crate::package_files::PackageFiles>>,
    id: String,
    dependencies: Vec<cloacina::TaskNamespace>,
    retry_policy: cloacina::retry::RetryPolicy,
    python_function: Py<PyAny>,
    on_success_callback: Option<Py<PyAny>>,
    on_failure_callback: Option<Py<PyAny>>,
    requires_handle: bool,
    cg_invocation: Option<CGInvocation>,
    /// The trigger rule of the task, as canonical `TriggerRule` JSON
    /// (CLOACINA-T-0763). It is `{"type":"Always"}` when the task declares no
    /// rule.
    trigger_rules: serde_json::Value,
    /// The time limit of the task, from `@task(timeout_seconds=N)`
    /// (CLOACINA-T-1014). With `None`, the limit of the executor applies.
    timeout: Option<std::time::Duration>,
    /// The agent pool, the CPU and memory requests and the inline mark of the
    /// task, from `@task(pool=.., cpu=.., memory=.., inline=..)`
    /// (CLOACINA-T-1027).
    placement: cloacina_workflow::TaskPlacement,
}

/// What the task body gives: the new task context, and the task handle when
/// the body took one.
type BodyOutcome = (
    cloacina::Context<serde_json::Value>,
    Option<cloacina::TaskHandle>,
);

/// Makes the `ExecutionFailed` error of the task `task_id`.
fn execution_failed(task_id: &str, message: String) -> cloacina::TaskError {
    cloacina::TaskError::ExecutionFailed {
        message,
        task_id: task_id.to_string(),
        timestamp: chrono::Utc::now(),
    }
}

/// Copies the entries of a task context, so that a blocking thread can make
/// a new context from them.
fn context_entries(
    context: &cloacina::Context<serde_json::Value>,
) -> Vec<(String, serde_json::Value)> {
    context
        .data()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Makes a task context from copied entries.
fn context_from_entries(
    entries: impl IntoIterator<Item = (String, serde_json::Value)>,
) -> cloacina::Context<serde_json::Value> {
    let mut context = cloacina::Context::new();
    for (k, v) in entries {
        context.insert(k, v).ok();
    }
    context
}

/// Puts each terminal output of a graph into the task context, under the
/// name of its terminal node. A value replaces the value of the same key.
fn put_terminal_outputs(
    context: &mut cloacina::Context<serde_json::Value>,
    terminals: Vec<(String, serde_json::Value)>,
) {
    for (name, value) in terminals {
        if context.get(&name).is_some() {
            let _ = context.update(&name, value);
        } else {
            let _ = context.insert(name, value);
        }
    }
}

// The functions below run with the interpreter lock held. Each one runs
// inside `Python::attach` on the blocking pool, never on an async worker
// thread (CLOACINA-T-0622).

/// Calls the task body with the context, and with a `TaskHandle` when the
/// task takes one. Gives the result of the call and the handle back.
fn call_body_with_handle(
    py: Python<'_>,
    function: &Py<PyAny>,
    py_context: &super::context::PyContext,
    task_handle: Option<cloacina::TaskHandle>,
    task_id: &str,
) -> Result<(PyResult<Py<PyAny>>, Option<cloacina::TaskHandle>), cloacina::TaskError> {
    let Some(handle) = task_handle else {
        return Ok((function.call1(py, (py_context.clone(),)), None));
    };
    let py_handle = Py::new(
        py,
        PyTaskHandle {
            inner: Some(handle),
        },
    )
    .map_err(|e| execution_failed(task_id, format!("Failed to create PyTaskHandle: {}", e)))?;
    let call_result = function.call1(py, (py_context.clone(), py_handle.clone_ref(py)));
    let recovered = py_handle.borrow_mut(py).inner.take();
    Ok((call_result, recovered))
}

/// Gives the context after the body returned `returned`.
///
/// `None` keeps the input context (`original`). Any other value must be a
/// `Context`.
fn body_output_context(
    py: Python<'_>,
    returned: Py<PyAny>,
    original: impl IntoIterator<Item = (String, serde_json::Value)>,
    task_id: &str,
) -> Result<cloacina::Context<serde_json::Value>, cloacina::TaskError> {
    if returned.is_none(py) {
        return Ok(context_from_entries(original));
    }
    let returned_context: super::context::PyContext = returned
        .extract(py)
        .map_err(|e| execution_failed(task_id, format!("Python task execution failed: {}", e)))?;
    Ok(returned_context.into_inner())
}

/// Makes the error of a body that raised, and calls `on_failure` with the
/// message and the input context.
///
/// The traceback goes with the failure as its details (CLOACINA-T-1024). The
/// callback gets the message only. An error of the callback goes to stderr.
fn body_failure(
    py: Python<'_>,
    error: &PyErr,
    py_context: super::context::PyContext,
    on_failure: Option<&Py<PyAny>>,
    task_id: &str,
) -> cloacina::TaskError {
    let error_message = format!("Python task execution failed: {}", error);
    let traceback = format_python_traceback(py, error);
    if let Some(callback) = on_failure
        && let Err(callback_err) = callback.call1(py, (task_id, &error_message, py_context))
    {
        eprintln!(
            "[cloaca] on_failure callback failed for task '{}': {}",
            task_id, callback_err
        );
    }
    execution_failed(
        task_id,
        cloacina::task_logs::with_error_details(&error_message, &traceback),
    )
}

/// Runs the task body: it calls the Python function and gives the new
/// context and the handle back.
fn call_body(
    py: Python<'_>,
    function: &Py<PyAny>,
    context: cloacina::Context<serde_json::Value>,
    task_handle: Option<cloacina::TaskHandle>,
    on_failure: Option<Py<PyAny>>,
    task_id: &str,
) -> Result<BodyOutcome, cloacina::TaskError> {
    let original = context.data().clone();
    let py_context = super::context::PyContext::from_rust_context(context);
    let (result, recovered_handle) =
        call_body_with_handle(py, function, &py_context, task_handle, task_id)?;
    match result {
        Ok(returned) => Ok((
            body_output_context(py, returned, original, task_id)?,
            recovered_handle,
        )),
        Err(e) => Err(body_failure(
            py,
            &e,
            py_context,
            on_failure.as_ref(),
            task_id,
        )),
    }
}

/// Calls the `post_invocation` callback with a copy of the context. Gives
/// the context that the callback returned, or `None` when it returned no
/// `Context`.
fn call_post_invocation(
    py: Python<'_>,
    post: &Py<PyAny>,
    entries: Vec<(String, serde_json::Value)>,
    removed_keys: Vec<String>,
) -> PyResult<Option<cloacina::Context<serde_json::Value>>> {
    let mut context = context_from_entries(entries);
    // CLOACINA-T-1723: the callback can return this copy, so it knows what
    // the body removed.
    context.take_out(removed_keys);
    let py_ctx = super::context::PyContext::from_rust_context(context);
    let returned = post.call1(py, (py_ctx,))?;
    if !returned.is_none(py)
        && let Ok(updated) = returned.extract::<super::context::PyContext>(py)
    {
        return Ok(Some(updated.into_inner()));
    }
    Ok(None)
}

impl PythonTaskWrapper {
    /// Runs `call` on the blocking pool. The thread holds the files of the
    /// package: it goes on when the caller stops its wait, for example at a
    /// time limit.
    fn blocking<R: Send + 'static>(
        &self,
        call: impl FnOnce() -> R + Send + 'static,
    ) -> tokio::task::JoinHandle<R> {
        let files = self.files.clone();
        tokio::task::spawn_blocking(move || {
            let _files = files;
            call()
        })
    }

    /// Calls the `on_failure` callback, if there is one, with a new
    /// `PyContext` made from the current task context.
    ///
    /// An error of the callback goes to stderr, and the task does not see it.
    /// The task already has its own terminal error to report.
    ///
    /// The callback runs on the blocking pool, NOT through a direct
    /// `Python::with_gil` on the async executor thread (CLOACINA-T-0622). That
    /// PyO3 and tokio deadlock hung scenario_30, and scenario_32 through the
    /// computation graph path. The function is `async`, so callers `.await`
    /// it. Only `spawn_blocking` takes the GIL.
    async fn fire_on_failure(
        &self,
        message: &str,
        context: &cloacina::Context<serde_json::Value>,
        on_failure: Option<&Py<PyAny>>,
    ) {
        let Some(callback) = on_failure else {
            return;
        };
        let callback = Python::attach(|py| callback.clone_ref(py));
        let task_id = self.id.clone();
        let message = message.to_string();
        let data = context_entries(context);
        let _ = self
            .blocking(move || {
                Python::attach(|py| {
                    let py_ctx =
                        super::context::PyContext::from_rust_context(context_from_entries(data));
                    if let Err(e) = callback.call1(py, (&task_id, &message, py_ctx)) {
                        eprintln!(
                            "[cloaca] on_failure callback failed for task '{}': {}",
                            task_id, e
                        );
                    }
                })
            })
            .await;
    }

    /// Calls `on_failure` with `message`, then gives the task error with the
    /// same message.
    async fn fail(
        &self,
        message: String,
        context: &cloacina::Context<serde_json::Value>,
        on_failure: Option<&Py<PyAny>>,
    ) -> cloacina::TaskError {
        self.fire_on_failure(&message, context, on_failure).await;
        execution_failed(&self.id, message)
    }

    /// Calls the `on_success` callback with the final context, on the
    /// blocking pool (CLOACINA-T-0622).
    ///
    /// The task waits for the callback, so the callback runs before the task
    /// completes. An error of the callback goes to stderr.
    async fn fire_on_success(
        &self,
        callback: Py<PyAny>,
        context: &cloacina::Context<serde_json::Value>,
    ) {
        let data = context_entries(context);
        let task_id = self.id.clone();
        let _ = self
            .blocking(move || {
                Python::attach(|py| {
                    let callback_context =
                        super::context::PyContext::from_rust_context(context_from_entries(data));
                    if let Err(e) = callback.call1(py, (&task_id, callback_context)) {
                        eprintln!(
                            "[cloaca] on_success callback failed for task '{}': {}",
                            task_id, e
                        );
                    }
                })
            })
            .await;
    }

    /// Runs the task body on the blocking pool, under the interpreter lock.
    ///
    /// The blocking thread does not inherit the span of the caller. The
    /// function enters it there, so that lines logged while the body runs
    /// keep the ids of the task (CLOACINA-T-1024).
    async fn run_body(
        &self,
        function: Py<PyAny>,
        context: cloacina::Context<serde_json::Value>,
        task_handle: Option<cloacina::TaskHandle>,
        on_failure: Option<Py<PyAny>>,
    ) -> Result<BodyOutcome, cloacina::TaskError> {
        let task_id = self.id.clone();
        let span = tracing::Span::current();
        self.blocking(move || {
            let _entered = span.enter();
            Python::attach(|py| {
                call_body(py, &function, context, task_handle, on_failure, &task_id)
            })
        })
        .await
        .map_err(|e| execution_failed(&self.id, format!("Task execution panicked: {}", e)))?
    }

    /// Makes the `PyContext` that the graph gets, on the blocking pool, not
    /// through a direct `Python::with_gil` on the async worker. That deadlock
    /// hung scenario_32, a task that invokes a graph (CLOACINA-T-0622).
    async fn graph_input_context(
        &self,
        context: &cloacina::Context<serde_json::Value>,
    ) -> Result<Py<PyAny>, cloacina::TaskError> {
        let data = context_entries(context);
        self.blocking(move || {
            Python::attach(|py| {
                Py::new(
                    py,
                    super::context::PyContext::from_rust_context(context_from_entries(data)),
                )
                .map(|p| p.into_any())
            })
        })
        .await
        .map_err(|e| {
            execution_failed(
                &self.id,
                format!("CG context materialization panicked: {}", e),
            )
        })?
        .map_err(|e| {
            execution_failed(
                &self.id,
                format!("failed to materialize PyContext for CG invocation: {}", e),
            )
        })
    }

    /// Runs the `post_invocation` callback on the blocking pool
    /// (CLOACINA-T-0622). It gives the context that the callback returned,
    /// else `context`. A callback that raises fails the task, after
    /// `on_failure`.
    async fn run_post_invocation(
        &self,
        post: &Py<PyAny>,
        context: cloacina::Context<serde_json::Value>,
        on_failure: Option<&Py<PyAny>>,
    ) -> Result<cloacina::Context<serde_json::Value>, cloacina::TaskError> {
        let post = Python::attach(|py| post.clone_ref(py));
        let data = context_entries(&context);
        let removed_keys = context.removed_keys().map(String::from).collect();
        let outcome = self
            .blocking(move || {
                Python::attach(|py| call_post_invocation(py, &post, data, removed_keys))
            })
            .await
            .map_err(|e| {
                execution_failed(
                    &self.id,
                    format!("post_invocation callback panicked: {}", e),
                )
            })?;
        match outcome {
            Ok(Some(updated)) => Ok(updated),
            Ok(None) => Ok(context),
            Err(e) => {
                let message = format!("post_invocation callback failed: {}", e);
                Err(self.fail(message, &context, on_failure).await)
            }
        }
    }

    /// Runs the trigger-less graph of `invokes=` with the task context, as the
    /// Rust `#[task(invokes = ...)]` does (CLOACINA-T-0540 M3, M5).
    ///
    /// Each terminal output goes into the context under the name of its
    /// node. Then the optional `post_invocation` callback runs. When the graph
    /// fails, the task fails
    /// after `on_failure`.
    async fn invoke_graph(
        &self,
        invocation: &CGInvocation,
        mut context: cloacina::Context<serde_json::Value>,
        on_failure: Option<&Py<PyAny>>,
    ) -> Result<cloacina::Context<serde_json::Value>, cloacina::TaskError> {
        let py_ctx = self.graph_input_context(&context).await?;
        match invocation.graph.execute_trigger_less(py_ctx).await {
            Ok(terminals) => put_terminal_outputs(&mut context, terminals),
            Err(graph_err) => {
                let message = format!(
                    "computation graph '{}' invocation failed: {}",
                    invocation.graph.name, graph_err
                );
                return Err(self.fail(message, &context, on_failure).await);
            }
        }

        match invocation.post_invocation.as_ref() {
            Some(post) => self.run_post_invocation(post, context, on_failure).await,
            None => Ok(context),
        }
    }
}

/// Gives the traceback of a Python exception, in the form of
/// `traceback.format_exception`.
///
/// The traceback holds the frames, the exception, and the exceptions that
/// caused it. It is empty when Python cannot format it.
pub(crate) fn format_python_traceback(py: Python<'_>, err: &PyErr) -> String {
    py.import("traceback")
        .and_then(|module| {
            module.call_method1(
                "format_exception",
                (err.get_type(py), err.value(py), err.traceback(py)),
            )
        })
        .and_then(|lines| lines.extract::<Vec<String>>())
        .map(|lines| lines.concat())
        .unwrap_or_default()
}

// SAFETY: PythonTaskWrapper holds PyObject fields which are not Send/Sync.
// This is safe because ALL access to PyObject fields goes through Python::with_gil()
// or tokio::task::spawn_blocking + Python::with_gil(), ensuring the GIL is held
// before any PyObject is touched. The execute() method clones PyObjects inside
// with_gil and runs Python calls inside spawn_blocking(with_gil(...)). No code
// path accesses PyObject fields without the GIL.
unsafe impl Send for PythonTaskWrapper {}
unsafe impl Sync for PythonTaskWrapper {}

#[async_trait]
impl cloacina::Task for PythonTaskWrapper {
    /// Runs the task in four steps: the body, the optional graph of
    /// `invokes=`, the optional `post_invocation`, then `on_success`.
    ///
    /// Each Python call runs on the blocking pool under the interpreter lock.
    /// This function only copies the callbacks under the lock and awaits.
    async fn execute(
        &self,
        context: cloacina::Context<serde_json::Value>,
    ) -> Result<cloacina::Context<serde_json::Value>, cloacina::TaskError> {
        let function = Python::attach(|py| self.python_function.clone_ref(py));
        let on_success =
            Python::attach(|py| self.on_success_callback.as_ref().map(|f| f.clone_ref(py)));
        let on_failure =
            Python::attach(|py| self.on_failure_callback.as_ref().map(|f| f.clone_ref(py)));
        let task_handle = self.requires_handle.then(cloacina::take_task_handle);

        let on_failure_for_body = Python::attach(|py| on_failure.as_ref().map(|f| f.clone_ref(py)));
        let (mut final_context, returned_handle) = self
            .run_body(function, context, task_handle, on_failure_for_body)
            .await?;

        if let Some(invocation) = self.cg_invocation.as_ref() {
            final_context = self
                .invoke_graph(invocation, final_context, on_failure.as_ref())
                .await?;
        }

        if let Some(callback) = on_success {
            self.fire_on_success(callback, &final_context).await;
        }

        if let Some(handle) = returned_handle {
            cloacina::return_task_handle(handle);
        }

        Ok(final_context)
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn dependencies(&self) -> &[cloacina::TaskNamespace] {
        &self.dependencies
    }

    fn retry_policy(&self) -> cloacina::retry::RetryPolicy {
        self.retry_policy.clone()
    }

    fn requires_handle(&self) -> bool {
        self.requires_handle
    }

    fn timeout(&self) -> Option<std::time::Duration> {
        self.timeout
    }

    fn placement(&self) -> cloacina_workflow::TaskPlacement {
        self.placement.clone()
    }

    fn checkpoint(
        &self,
        _context: &cloacina::Context<serde_json::Value>,
    ) -> Result<(), cloacina::CheckpointError> {
        Ok(())
    }

    fn trigger_rules(&self) -> serde_json::Value {
        // CLOACINA-T-0763: return the task's authored rule (Always by default) so a
        // gated Python task is evaluated by the same planner as Rust → Skipped.
        self.trigger_rules.clone()
    }

    fn code_fingerprint(&self) -> Option<String> {
        None
    }
}

/// Builds the retry policy from the parameters of the Python decorator.
///
/// An unknown `retry_backoff` or `retry_condition` string raises
/// `ValueError` (CLOACINA-T-0930). Before, a typo such as
/// `retry_backoff="exponentail"` gave a fixed backoff with no error. An
/// unknown condition retried ALL errors. The workflow then had a retry
/// behavior that its author did not ask for. The error is intentional: only a
/// wrong configuration got the old default.
fn build_retry_policy(
    retry_attempts: Option<usize>,
    retry_backoff: Option<String>,
    retry_delay_ms: Option<u64>,
    retry_max_delay_ms: Option<u64>,
    retry_condition: Option<String>,
    retry_jitter: Option<bool>,
) -> PyResult<cloacina::retry::RetryPolicy> {
    use cloacina::retry::*;
    use std::time::Duration;

    let mut builder = RetryPolicy::builder();

    if let Some(attempts) = retry_attempts {
        builder = builder.max_attempts(attempts as i32);
    }

    if let Some(backoff) = retry_backoff {
        let strategy = match backoff.as_str() {
            "fixed" => BackoffStrategy::Fixed,
            "linear" => BackoffStrategy::Linear { multiplier: 1.0 },
            "exponential" => BackoffStrategy::Exponential {
                base: 2.0,
                multiplier: 1.0,
            },
            other => {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "unknown retry_backoff {other:?}: expected one of \
                     \"fixed\", \"linear\", \"exponential\""
                )));
            }
        };
        builder = builder.backoff_strategy(strategy);
    }

    if let Some(delay) = retry_delay_ms {
        builder = builder.initial_delay(Duration::from_millis(delay));
    }

    if let Some(max_delay) = retry_max_delay_ms {
        builder = builder.max_delay(Duration::from_millis(max_delay));
    }

    if let Some(condition) = retry_condition {
        let retry_cond = match condition.as_str() {
            "never" => RetryCondition::Never,
            "transient" => RetryCondition::TransientOnly,
            "all" => RetryCondition::AllErrors,
            other => {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "unknown retry_condition {other:?}: expected one of \
                     \"never\", \"transient\", \"all\""
                )));
            }
        };
        builder = builder.retry_condition(retry_cond);
    }

    if let Some(jitter) = retry_jitter {
        builder = builder.with_jitter(jitter);
    }

    Ok(builder.build())
}

/// The decorator class that holds the task configuration.
#[pyclass]
pub struct TaskDecorator {
    id: Option<String>,
    dependencies: Vec<Py<PyAny>>,
    retry_policy: cloacina::retry::RetryPolicy,
    on_success: Option<Py<PyAny>>,
    on_failure: Option<Py<PyAny>>,
    /// `invokes=GraphHandle`: an instance of `ComputationGraphBuilder`, or
    /// any object with a `NAME`, that names a trigger-less graph.
    invokes: Option<Py<PyAny>>,
    /// `post_invocation=fn`. It has an effect only with `invokes`.
    post_invocation: Option<Py<PyAny>>,
    /// `trigger_rules=...`, as canonical `TriggerRule` JSON (CLOACINA-T-0763).
    trigger_rules: serde_json::Value,
    /// `timeout_seconds=N`: the time limit of the task (CLOACINA-T-1014).
    timeout: Option<std::time::Duration>,
    /// `pool=`, `cpu=`, `memory=` and `inline=` (CLOACINA-T-1027). The
    /// decorator checks them when Python calls it.
    placement: cloacina_workflow::TaskPlacement,
}

#[pymethods]
impl TaskDecorator {
    /// Registers `func` as a task of the current workflow context, and gives back `func`.
    ///
    /// The task ID is the `id` of the decorator, or the `__name__` of `func`.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when this thread has no workflow context, or when no runtime scope is
    /// open.
    /// Returns an error when Python cannot read `__name__` or `__code__` of `func`.
    /// Returns a `ValueError` when a dependency is not a string or a function with a string
    /// `__name__`.
    /// Returns a `ValueError` when `post_invocation` has no `invokes`.
    /// Returns a `ValueError` when `invokes` has no `NAME`, names no registered graph, or names a
    /// graph with a reactor.
    pub fn __call__(&self, py: Python, func: Py<PyAny>) -> PyResult<Py<PyAny>> {
        let context = current_workflow_context()?;

        let task_id = if let Some(id) = &self.id {
            id.clone()
        } else {
            func.getattr(py, "__name__")?.extract::<String>(py)?
        };

        let has_handle = {
            let code = func.getattr(py, "__code__")?;
            let argcount: usize = code.getattr(py, "co_argcount")?.extract(py)?;
            if argcount >= 2 {
                let varnames: Vec<String> = code.getattr(py, "co_varnames")?.extract(py)?;
                matches!(
                    varnames.get(1).map(|s| s.as_str()),
                    Some("handle" | "task_handle")
                )
            } else {
                false
            }
        };

        let deps = match self.convert_dependencies_to_namespaces(py, &context) {
            Ok(deps) => deps,
            Err(e) => {
                eprintln!("Error converting dependencies: {}", e);
                return Err(e);
            }
        };
        let policy = self.retry_policy.clone();
        let trigger_rules = self.trigger_rules.clone();
        let timeout = self.timeout;
        let placement = self.placement.clone();
        let function = func.clone_ref(py);
        let on_success_cb = self.on_success.as_ref().map(|f| f.clone_ref(py));
        let on_failure_cb = self.on_failure.as_ref().map(|f| f.clone_ref(py));

        // Validate `invokes` / `post_invocation` at decoration time. The
        // referenced graph must already be registered (the ComputationGraphBuilder's
        // `with` block must precede the @task that invokes it) and must be
        // trigger-less. Mirrors Rust CLOACINA-T-0540 M3 / M5.
        if self.post_invocation.is_some() && self.invokes.is_none() {
            return Err(PyValueError::new_err(
                "@cloaca.task: `post_invocation` requires `invokes=...` to be set",
            ));
        }
        let cg_invocation = match self.invokes.as_ref() {
            None => None,
            Some(handle) => {
                let bound = handle.bind(py);
                if !bound.hasattr("NAME")? {
                    return Err(PyValueError::new_err(
                        "@cloaca.task(invokes=...): expected a ComputationGraphBuilder \
                         instance (must expose a `NAME` attribute)",
                    ));
                }
                let graph_name: String = bound.getattr("NAME")?.extract()?;
                let graph =
                    crate::computation_graph::get_graph_executor(&graph_name).ok_or_else(|| {
                        PyValueError::new_err(format!(
                            "@cloaca.task(invokes=...): graph '{}' is not registered. \
                             The `with ComputationGraphBuilder(...)` block must run before \
                             the @cloaca.task decorator that references it.",
                            graph_name
                        ))
                    })?;
                if graph.has_reactor {
                    return Err(PyValueError::new_err(format!(
                        "@cloaca.task(invokes=...): graph '{}' is reactor-triggered. \
                         Tasks may only invoke trigger-less graphs (omit `reactor=...` \
                         on the ComputationGraphBuilder).",
                        graph_name
                    )));
                }
                let post_invocation = self.post_invocation.as_ref().map(|f| f.clone_ref(py));
                Some(CGInvocation {
                    graph,
                    post_invocation,
                })
            }
        };
        let cg_invocation_arc = cg_invocation.map(Arc::new);

        let shared_function = Arc::new(function);
        let shared_on_success = on_success_cb.map(Arc::new);
        let shared_on_failure = on_failure_cb.map(Arc::new);
        let (tenant_id, package_name, workflow_id) = context.as_components();
        let namespace =
            cloacina::TaskNamespace::new(tenant_id, package_name, workflow_id, &task_id);

        let rt = crate::runtime_scope::current_runtime().ok_or_else(|| {
            PyValueError::new_err(
                "@task decorator called outside a Runtime scope — install a ScopedRuntime \
                 before importing Python workflow modules",
            )
        })?;
        py.detach(|| {
            rt.register_task(namespace.clone(), {
                let task_id_clone = task_id.clone();
                let deps_clone = deps.clone();
                let policy_clone = policy.clone();
                let function_arc = shared_function.clone();
                let on_success_arc = shared_on_success.clone();
                let on_failure_arc = shared_on_failure.clone();
                let cg_invocation_arc_inner = cg_invocation_arc.clone();
                let trigger_rules_clone = trigger_rules.clone();
                let files = crate::package_files::imported_files();
                move || {
                    let function_clone = Python::attach(|py| function_arc.clone_ref(py));
                    let on_success_clone =
                        Python::attach(|py| on_success_arc.as_ref().map(|f| f.clone_ref(py)));
                    let on_failure_clone =
                        Python::attach(|py| on_failure_arc.as_ref().map(|f| f.clone_ref(py)));
                    let cg_invocation_clone = cg_invocation_arc_inner.as_ref().map(|cg| {
                        Python::attach(|py| CGInvocation {
                            graph: cg.graph.clone(),
                            post_invocation: cg.post_invocation.as_ref().map(|f| f.clone_ref(py)),
                        })
                    });
                    Arc::new(PythonTaskWrapper {
                        files: files.clone(),
                        id: task_id_clone.clone(),
                        dependencies: deps_clone.clone(),
                        retry_policy: policy_clone.clone(),
                        python_function: function_clone,
                        on_success_callback: on_success_clone,
                        on_failure_callback: on_failure_clone,
                        requires_handle: has_handle,
                        cg_invocation: cg_invocation_clone,
                        trigger_rules: trigger_rules_clone.clone(),
                        timeout,
                        placement: placement.clone(),
                    }) as Arc<dyn cloacina::Task>
                }
            });
        });

        Ok(func)
    }
}

impl TaskDecorator {
    /// Converts the dependencies (strings and function objects) to
    /// `TaskNamespace` objects.
    fn convert_dependencies_to_namespaces(
        &self,
        py: Python,
        context: &PyWorkflowContext,
    ) -> PyResult<Vec<cloacina::TaskNamespace>> {
        let mut namespace_deps = Vec::new();

        for (i, dep) in self.dependencies.iter().enumerate() {
            let task_name = match dep.extract::<String>(py) {
                Ok(string_dep) => string_dep,
                _ => match dep.bind(py).hasattr("__name__") {
                    Ok(true) => match dep.getattr(py, "__name__") {
                        Ok(name_obj) => match name_obj.extract::<String>(py) {
                            Ok(func_name) => func_name,
                            Err(e) => {
                                return Err(PyValueError::new_err(format!(
                                    "Dependency {} has __name__ but it's not a string: {}",
                                    i, e
                                )));
                            }
                        },
                        Err(e) => {
                            return Err(PyValueError::new_err(format!(
                                "Failed to get __name__ from dependency {}: {}",
                                i, e
                            )));
                        }
                    },
                    Ok(false) => {
                        return Err(PyValueError::new_err(format!(
                            "Dependency {} must be either a string or a function object with __name__ attribute",
                            i
                        )));
                    }
                    Err(e) => {
                        return Err(PyValueError::new_err(format!(
                            "Failed to check if dependency {} has __name__ attribute: {}",
                            i, e
                        )));
                    }
                },
            };

            let (tenant_id, package_name, workflow_id) = context.as_components();
            namespace_deps.push(cloacina::TaskNamespace::new(
                tenant_id,
                package_name,
                workflow_id,
                &task_name,
            ));
        }

        Ok(namespace_deps)
    }
}

/// The `@task` decorator with no priority: [`task_py`] with
/// `priority = None`. It is for callers in Rust.
///
/// # Errors
///
/// Returns the errors of [`task_py`].
#[allow(clippy::too_many_arguments)]
pub fn task(
    py: Python,
    id: Option<String>,
    dependencies: Option<Vec<Py<PyAny>>>,
    retry: Option<crate::bindings::PyRetryPolicy>,
    retry_attempts: Option<usize>,
    retry_backoff: Option<String>,
    retry_delay_ms: Option<u64>,
    retry_max_delay_ms: Option<u64>,
    retry_condition: Option<String>,
    retry_jitter: Option<bool>,
    on_success: Option<Py<PyAny>>,
    on_failure: Option<Py<PyAny>>,
    invokes: Option<Py<PyAny>>,
    post_invocation: Option<Py<PyAny>>,
    trigger_rules: Option<Py<PyAny>>,
    timeout_seconds: Option<u64>,
    pool: Option<String>,
    cpu: Option<Py<PyAny>>,
    memory: Option<Py<PyAny>>,
    inline: bool,
) -> PyResult<TaskDecorator> {
    task_py(
        py,
        id,
        dependencies,
        retry,
        retry_attempts,
        retry_backoff,
        retry_delay_ms,
        retry_max_delay_ms,
        retry_condition,
        retry_jitter,
        on_success,
        on_failure,
        invokes,
        post_invocation,
        trigger_rules,
        timeout_seconds,
        pool,
        cpu,
        memory,
        inline,
        None,
    )
}

/// The Python `@task` decorator.
///
/// It registers the function as a task of the current workflow context.
///
/// # Errors
///
/// Returns a `ValueError` when the call gives `retry` and a `retry_*` keyword together.
/// Returns a `ValueError` when `retry_backoff` or `retry_condition` is not a known value.
/// Returns an error when `trigger_rules` is not valid.
/// Returns a `ValueError` when `timeout_seconds` is 0, or when `priority` or the placement is not
/// valid.
/// Returns a `TypeError` when `cpu` or `memory` is not a string or a number.
#[pyfunction(name = "task")]
#[pyo3(signature = (
    *,
    id = None,
    dependencies = None,
    retry = None,
    retry_attempts = None,
    retry_backoff = None,
    retry_delay_ms = None,
    retry_max_delay_ms = None,
    retry_condition = None,
    retry_jitter = None,
    on_success = None,
    on_failure = None,
    invokes = None,
    post_invocation = None,
    trigger_rules = None,
    timeout_seconds = None,
    pool = None,
    cpu = None,
    memory = None,
    inline = false,
    priority = None
))]
#[allow(clippy::too_many_arguments)]
pub fn task_py(
    py: Python,
    id: Option<String>,
    dependencies: Option<Vec<Py<PyAny>>>,
    retry: Option<crate::bindings::PyRetryPolicy>,
    retry_attempts: Option<usize>,
    retry_backoff: Option<String>,
    retry_delay_ms: Option<u64>,
    retry_max_delay_ms: Option<u64>,
    retry_condition: Option<String>,
    retry_jitter: Option<bool>,
    on_success: Option<Py<PyAny>>,
    on_failure: Option<Py<PyAny>>,
    invokes: Option<Py<PyAny>>,
    post_invocation: Option<Py<PyAny>>,
    trigger_rules: Option<Py<PyAny>>,
    timeout_seconds: Option<u64>,
    pool: Option<String>,
    cpu: Option<Py<PyAny>>,
    memory: Option<Py<PyAny>>,
    inline: bool,
    priority: Option<i64>,
) -> PyResult<TaskDecorator> {
    // CLOACINA-T-0882: two retry-authoring surfaces exist — the `retry_*` kwargs
    // and a `RetryPolicy` value object. Accept either, never both: silently
    // preferring one would make the ignored surface look effective, which is
    // exactly the "exposed but does nothing" failure this ticket was filed for.
    let kwargs_used: &[(&str, bool)] = &[
        ("retry_attempts", retry_attempts.is_some()),
        ("retry_backoff", retry_backoff.is_some()),
        ("retry_delay_ms", retry_delay_ms.is_some()),
        ("retry_max_delay_ms", retry_max_delay_ms.is_some()),
        ("retry_condition", retry_condition.is_some()),
        ("retry_jitter", retry_jitter.is_some()),
    ];
    let conflicting: Vec<&str> = kwargs_used
        .iter()
        .filter(|(_, used)| *used)
        .map(|(name, _)| *name)
        .collect();

    let retry_policy = match retry {
        Some(policy) => {
            if !conflicting.is_empty() {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "@task(retry=RetryPolicy(...)) cannot be combined with the \
                     retry_* keyword arguments (got: {}). Use the RetryPolicy \
                     object OR the keywords, not both.",
                    conflicting.join(", ")
                )));
            }
            policy.to_rust()
        }
        None => build_retry_policy(
            retry_attempts,
            retry_backoff,
            retry_delay_ms,
            retry_max_delay_ms,
            retry_condition,
            retry_jitter,
        )?,
    };

    // CLOACINA-T-0763: parse + validate the trigger rule (default = Always).
    let trigger_rules = match trigger_rules {
        Some(obj) => crate::trigger_rules::parse_trigger_rules(py, &obj)?,
        None => serde_json::json!({ "type": "Always" }),
    };

    // CLOACINA-T-1014: the task's own time limit. Zero is refused: a task
    // that can never finish in time is an authoring mistake.
    if timeout_seconds == Some(0) {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "@task(timeout_seconds=...) must be greater than 0",
        ));
    }
    let timeout = timeout_seconds.map(std::time::Duration::from_secs);

    // CLOACINA-T-1027: the agent pool, the CPU and memory requests and the
    // inline mark. Checked here, when the decorator is called, by the same
    // rules as `#[task]` and the server's pool routes.
    let placement = cloacina_workflow::TaskPlacement {
        pool,
        cpu: quantity_argument(py, "cpu", cpu)?,
        memory: quantity_argument(py, "memory", memory)?,
        inline,
        // CLOACINA-T-1045: 0 (the highest) to 10.
        priority: match priority {
            Some(value) => Some(
                cloacina_workflow::priority::validate_priority(value).map_err(|e| {
                    pyo3::exceptions::PyValueError::new_err(format!("@task(priority: {e})"))
                })?,
            ),
            None => None,
        },
        workflow_priority: None,
    };
    placement
        .validate()
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(format!("@task({e})")))?;

    Ok(TaskDecorator {
        id,
        dependencies: dependencies.unwrap_or_default(),
        retry_policy,
        on_success,
        on_failure,
        invokes,
        post_invocation,
        trigger_rules,
        timeout,
        placement,
    })
}

/// Reads a `cpu=` or `memory=` argument of `@task` (CLOACINA-T-1027).
///
/// The value is a string with a Kubernetes quantity (`"500m"`, `"32Gi"`), or a
/// number (`4`, `0.5`). The function uses the text of a number. Another value
/// raises `TypeError`.
fn quantity_argument(py: Python, name: &str, value: Option<Py<PyAny>>) -> PyResult<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.bind(py);
    if value.is_none() {
        return Ok(None);
    }
    if let Ok(text) = value.extract::<String>() {
        return Ok(Some(text));
    }
    let is_bool = value.is_instance_of::<pyo3::types::PyBool>();
    let is_number = value.is_instance_of::<pyo3::types::PyInt>()
        || value.is_instance_of::<pyo3::types::PyFloat>();
    if is_number && !is_bool {
        return Ok(Some(value.str()?.extract::<String>()?));
    }
    Err(pyo3::exceptions::PyTypeError::new_err(format!(
        "@task({name}=...) must be a string with a Kubernetes quantity (for example \
         \"500m\" or \"32Gi\") or a number"
    )))
}

#[cfg(test)]
mod m3_tests {
    use super::*;
    use crate::computation_graph;
    use crate::reactor;
    use crate::runtime_scope::ScopedRuntime;
    use pyo3::ffi::c_str;
    use serial_test::serial;
    use std::sync::Arc;

    /// Gives the cloaca decorators that a Python `with` or decorator block needs.
    fn build_locals(py: Python<'_>) -> Bound<'_, pyo3::types::PyDict> {
        let locals = pyo3::types::PyDict::new(py);
        locals
            .set_item(
                "node",
                pyo3::wrap_pyfunction!(computation_graph::node, py).unwrap(),
            )
            .unwrap();
        locals
            .set_item(
                "ComputationGraphBuilder",
                py.get_type::<computation_graph::PyComputationGraphBuilder>(),
            )
            .unwrap();
        locals
            .set_item(
                "reactor",
                pyo3::wrap_pyfunction!(reactor::reactor, py).unwrap(),
            )
            .unwrap();
        locals
    }

    #[tokio::test]
    #[serial]
    async fn test_task_invokes_trigger_less_routes_terminal_into_context() {
        Python::initialize();

        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();

        // Build a trigger-less graph and a task that invokes it.
        Python::attach(|py| {
            super::push_workflow_context(super::PyWorkflowContext::new(
                "public",
                "embedded",
                "m3_test_wf",
            ));
            let globals = py.import("builtins").unwrap().dict();
            let locals = build_locals(py);

            py.run(
                c_str!(
                    r#"
score_graph = ComputationGraphBuilder("score_graph", graph={"score": {}})
with score_graph:
    @node
    def score(ctx):
        return {"score": 99}
"#
                ),
                Some(&globals),
                Some(&locals),
            )
            .unwrap();

            // Pull the live builder back out for the @task decorator below.
            let score_graph = locals.get_item("score_graph").unwrap().unwrap();

            let decorator = task(
                py,
                Some("scorer".to_string()),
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
                Some(score_graph.unbind()),
                None,
                None,
                None,
                None,
                None,
                None,
                false,
            )
            .unwrap();

            let user_fn = py
                .eval(c_str!("lambda ctx: ctx"), Some(&globals), Some(&locals))
                .unwrap();
            decorator.__call__(py, user_fn.into()).unwrap();
            super::pop_workflow_context();
        });

        let ns = cloacina::TaskNamespace::new("public", "embedded", "m3_test_wf", "scorer");
        let task = rt.get_task(&ns).expect("scorer task registered");

        let ctx = cloacina::Context::new();
        let out_ctx = task.execute(ctx).await.unwrap();

        let score_value = out_ctx
            .get("score")
            .expect("terminal 'score' should be routed into the context");
        assert_eq!(score_value, &serde_json::json!({"score": 99}));
    }

    #[tokio::test]
    #[serial]
    async fn test_task_post_invocation_runs_after_graph() {
        Python::initialize();

        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();

        Python::attach(|py| {
            super::push_workflow_context(super::PyWorkflowContext::new(
                "public",
                "embedded",
                "m3_post_wf",
            ));
            let globals = py.import("builtins").unwrap().dict();
            let locals = build_locals(py);

            py.run(
                c_str!(
                    r#"
g = ComputationGraphBuilder("post_graph", graph={"emit": {}})
with g:
    @node
    def emit(ctx):
        return {"emitted": True}

def post(ctx):
    ctx.set("post_ran", True)
    return ctx
"#
                ),
                Some(&globals),
                Some(&locals),
            )
            .unwrap();

            let g = locals.get_item("g").unwrap().unwrap();
            let post = locals.get_item("post").unwrap().unwrap();

            let decorator = task(
                py,
                Some("post_task".to_string()),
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
                Some(g.unbind()),
                Some(post.unbind()),
                None,
                None,
                None,
                None,
                None,
                false,
            )
            .unwrap();

            let user_fn = py
                .eval(c_str!("lambda ctx: ctx"), Some(&globals), Some(&locals))
                .unwrap();
            decorator.__call__(py, user_fn.into()).unwrap();
            super::pop_workflow_context();
        });

        let ns = cloacina::TaskNamespace::new("public", "embedded", "m3_post_wf", "post_task");
        let task = rt.get_task(&ns).expect("post_task registered");
        let out_ctx = task.execute(cloacina::Context::new()).await.unwrap();

        assert_eq!(
            out_ctx.get("emit").expect("terminal routed"),
            &serde_json::json!({"emitted": true})
        );
        assert_eq!(
            out_ctx.get("post_ran").expect("post_invocation ran"),
            &serde_json::json!(true)
        );
    }

    // CLOACINA-T-1014: `@task(timeout_seconds=N)` gives the task a time limit
    // of its own, which the executors read through `Task::timeout()`.
    #[test]
    #[serial]
    fn test_task_timeout_seconds_reaches_the_task() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();

        Python::attach(|py| {
            super::push_workflow_context(super::PyWorkflowContext::new(
                "public",
                "embedded",
                "t1014_timeout",
            ));
            for (id, limit) in [("long", Some(600u64)), ("plain", None)] {
                let decorator = task(
                    py,
                    Some(id.to_string()),
                    None,
                    None,
                    Some(0),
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
                    limit,
                    None,
                    None,
                    None,
                    false,
                )
                .unwrap();
                let user_fn = py.eval(c_str!("lambda ctx: ctx"), None, None).unwrap();
                decorator.__call__(py, user_fn.into()).unwrap();
            }
            super::pop_workflow_context();
        });

        let get = |id: &str| {
            rt.get_task(&cloacina::TaskNamespace::new(
                "public",
                "embedded",
                "t1014_timeout",
                id,
            ))
            .expect("the task is registered")
        };
        assert_eq!(
            get("long").timeout(),
            Some(std::time::Duration::from_secs(600))
        );
        assert_eq!(get("long").retry_policy().max_attempts, 0);
        assert_eq!(get("plain").timeout(), None);
    }

    // CLOACINA-T-1024: a failed Python task keeps its traceback as the
    // details of the failure; the message stays the exception type and text.
    #[tokio::test]
    #[serial]
    async fn test_failed_task_keeps_its_traceback_as_details() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();

        Python::attach(|py| {
            super::push_workflow_context(super::PyWorkflowContext::new(
                "public",
                "embedded",
                "t1024_traceback",
            ));
            let decorator = task(
                py,
                Some("boom".to_string()),
                None,
                None,
                Some(0),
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
            let locals = pyo3::types::PyDict::new(py);
            py.run(
                c_str!(
                    "def inner(ctx):\n    raise ValueError('bad row 7')\n\n\
                     def boom(ctx):\n    try:\n        inner(ctx)\n    \
                     except ValueError as e:\n        \
                     raise RuntimeError('load failed') from e\n"
                ),
                Some(&locals),
                Some(&locals),
            )
            .unwrap();
            let user_fn = locals.get_item("boom").unwrap().unwrap();
            decorator.__call__(py, user_fn.unbind()).unwrap();
            super::pop_workflow_context();
        });

        let ns = cloacina::TaskNamespace::new("public", "embedded", "t1024_traceback", "boom");
        let task = rt.get_task(&ns).expect("the task is registered");
        let err = task
            .execute(cloacina::Context::new())
            .await
            .expect_err("the task raises");
        let text = err.to_string();
        let (message, details) = cloacina::task_logs::split_error_details(&text);

        assert_eq!(
            message,
            "Task execution failed: Python task execution failed: RuntimeError: load failed"
        );
        let details = details.expect("the traceback is kept");
        assert!(
            details.contains("Traceback (most recent call last):"),
            "{details}"
        );
        assert!(details.contains("in boom"), "{details}");
        assert!(details.contains("in inner"), "{details}");
        // The exception it was raised from is there too.
        assert!(details.contains("ValueError: bad row 7"), "{details}");
        assert!(
            details.trim_end().ends_with("RuntimeError: load failed"),
            "{details}"
        );
        assert!(details.len() <= cloacina::task_logs::MAX_ERROR_DETAILS_BYTES + 64);
    }

    #[test]
    #[serial]
    fn test_task_timeout_seconds_of_zero_is_refused() {
        Python::initialize();
        Python::attach(|py| {
            let err = task(
                py,
                Some("zero".to_string()),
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
                Some(0),
                None,
                None,
                None,
                false,
            )
            .err()
            .expect("zero is refused");
            assert!(err.to_string().contains("greater than 0"));
        });
    }

    // CLOACINA-T-1027: `@task(pool=, cpu=, memory=, inline=)` reach the task,
    // which the planner and the fleet read through `Task::placement()`.
    #[test]
    #[serial]
    fn test_task_pool_and_requests_reach_the_task() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();
        Python::attach(|py| {
            super::push_workflow_context(super::PyWorkflowContext::new(
                "public",
                "embedded",
                "t1027_placement",
            ));
            let text = |s: &str| -> Option<Py<PyAny>> {
                Some(pyo3::types::PyString::new(py, s).into_any().unbind())
            };
            let four: Option<Py<PyAny>> = Some(py.eval(c_str!("4"), None, None).unwrap().unbind());
            for (id, pool, cpu, memory, inline) in [
                ("big", Some("large"), four, text("32Gi"), true),
                ("small", None, text("500m"), text("512Mi"), false),
                ("plain", None, None, None, false),
            ] {
                let decorator = task(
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
                    pool.map(str::to_string),
                    cpu,
                    memory,
                    inline,
                )
                .unwrap();
                let user_fn = py.eval(c_str!("lambda ctx: ctx"), None, None).unwrap();
                decorator.__call__(py, user_fn.into()).unwrap();
            }
            super::pop_workflow_context();
        });

        let get = |id: &str| {
            rt.get_task(&cloacina::TaskNamespace::new(
                "public",
                "embedded",
                "t1027_placement",
                id,
            ))
            .expect("the task is registered")
            .placement()
        };
        let big = get("big");
        assert_eq!(big.pool_name(), "large");
        assert_eq!(big.cpu_millis(), Some(4000));
        assert_eq!(big.memory_bytes(), Some(32 << 30));
        assert!(big.inline);
        let small = get("small");
        assert_eq!(small.pool_name(), "default");
        assert_eq!(small.cpu_millis(), Some(500));
        assert_eq!(small.memory_bytes(), Some(512 << 20));
        assert!(!small.inline);
        assert!(get("plain").is_default());
    }

    #[test]
    #[serial]
    fn test_task_bad_pool_or_quantity_is_refused() {
        Python::initialize();
        Python::attach(|py| {
            let text = |s: &str| -> Option<Py<PyAny>> {
                Some(pyo3::types::PyString::new(py, s).into_any().unbind())
            };
            let eval = |code: &std::ffi::CStr| -> Option<Py<PyAny>> {
                Some(py.eval(code, None, None).unwrap().unbind())
            };
            type Case<'a> = (
                Option<&'a str>,
                Option<Py<PyAny>>,
                Option<Py<PyAny>>,
                &'a str,
            );
            let cases: Vec<Case<'_>> = vec![
                (Some("Large_Pool"), None, None, "pool:"),
                (None, text("lots"), None, "cpu:"),
                (None, text("0"), None, "cpu:"),
                (None, None, text("32GB"), "memory:"),
                (None, None, eval(c_str!("-1")), "memory:"),
                (None, eval(c_str!("True")), None, "must be a string"),
                (None, None, eval(c_str!("[1]")), "must be a string"),
            ];
            for (pool, cpu, memory, needle) in cases {
                let err = task(
                    py,
                    Some("bad".to_string()),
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
                    pool.map(str::to_string),
                    cpu,
                    memory,
                    false,
                )
                .err()
                .unwrap_or_else(|| panic!("a bad value is refused ({needle})"));
                assert!(err.to_string().contains(needle), "{needle}: {err}");
            }
        });
    }

    #[test]
    #[serial]
    fn test_task_post_invocation_without_invokes_errors() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt).unwrap();

        Python::attach(|py| {
            super::push_workflow_context(super::PyWorkflowContext::new(
                "public",
                "embedded",
                "m3_no_invokes",
            ));
            let post = py.eval(c_str!("lambda ctx: ctx"), None, None).unwrap();
            let decorator = task(
                py,
                Some("bad".to_string()),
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
                Some(post.unbind()),
                None,
                None,
                None,
                None,
                None,
                false,
            )
            .unwrap();

            let user_fn = py.eval(c_str!("lambda ctx: ctx"), None, None).unwrap();
            let err = decorator.__call__(py, user_fn.into()).unwrap_err();
            assert!(err.to_string().contains("post_invocation"));
            super::pop_workflow_context();
        });
    }

    #[test]
    #[serial]
    fn test_task_invokes_reactor_triggered_graph_rejected() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt).unwrap();

        Python::attach(|py| {
            super::push_workflow_context(super::PyWorkflowContext::new(
                "public",
                "embedded",
                "m3_reactor_target",
            ));
            let globals = py.import("builtins").unwrap().dict();
            let locals = build_locals(py);

            py.run(
                c_str!(
                    r#"
@reactor(name="rx_for_invokes", accumulators=["a"], mode="when_any")
class RxForInvokes: pass

g = ComputationGraphBuilder("reactor_graph", reactor=RxForInvokes,
                            graph={"e": {"inputs": ["a"]}})
with g:
    @node
    def e(a):
        return {"x": 1}
"#
                ),
                Some(&globals),
                Some(&locals),
            )
            .unwrap();

            let g = locals.get_item("g").unwrap().unwrap();
            let user_fn = py.eval(c_str!("lambda ctx: ctx"), None, None).unwrap();
            let decorator = task(
                py,
                Some("rx_invoker".to_string()),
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
                Some(g.unbind()),
                None,
                None,
                None,
                None,
                None,
                None,
                false,
            )
            .unwrap();
            let err = decorator.__call__(py, user_fn.into()).unwrap_err();
            assert!(err.to_string().contains("reactor-triggered"));
            super::pop_workflow_context();
        });
    }

    /// Runs `source` with the graph decorators in scope, then registers its
    /// `body` function as the task `id` of the workflow `workflow`.
    ///
    /// The source can also define `on_success`, `on_failure`, `g` (a
    /// trigger-less graph) and `post`. The function gives the dict of the
    /// names that the source defined.
    fn register_task_from_source(
        workflow: &str,
        id: &str,
        source: &std::ffi::CStr,
    ) -> Py<pyo3::types::PyDict> {
        Python::attach(|py| {
            super::push_workflow_context(super::PyWorkflowContext::new(
                "public", "embedded", workflow,
            ));
            let names = build_locals(py);
            py.run(source, Some(&names), Some(&names)).unwrap();
            let get = |name: &str| names.get_item(name).unwrap().map(Bound::unbind);
            let decorator = task(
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
                get("on_success"),
                get("on_failure"),
                get("g"),
                get("post"),
                None,
                None,
                None,
                None,
                None,
                false,
            )
            .unwrap();
            decorator.__call__(py, get("body").unwrap()).unwrap();
            super::pop_workflow_context();
            names.unbind()
        })
    }

    /// Gives the `calls` list that the callbacks of a source fill.
    fn recorded_calls(names: &Py<pyo3::types::PyDict>) -> Vec<String> {
        Python::attach(|py| {
            names
                .bind(py)
                .get_item("calls")
                .unwrap()
                .expect("the source defines calls")
                .extract()
                .unwrap()
        })
    }

    /// Callbacks that record each call, with the sorted context keys.
    const RECORDING_CALLBACKS: &str = r#"
calls = []

def on_success(task_id, ctx):
    calls.append("success:" + task_id + ":" + ",".join(sorted(ctx.to_dict().keys())))

def on_failure(task_id, message, ctx):
    calls.append("failure:" + task_id + ":" + message)
"#;

    fn source_with_callbacks(rest: &str) -> std::ffi::CString {
        std::ffi::CString::new(format!("{RECORDING_CALLBACKS}\n{rest}")).unwrap()
    }

    fn get_task(rt: &cloacina::Runtime, workflow: &str, id: &str) -> Arc<dyn cloacina::Task> {
        rt.get_task(&cloacina::TaskNamespace::new(
            "public", "embedded", workflow, id,
        ))
        .expect("the task is registered")
    }

    /// A body that returns `None` keeps the input context, and `on_success`
    /// sees that context.
    #[tokio::test]
    #[serial]
    async fn test_body_returning_none_keeps_the_context() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();
        let source = source_with_callbacks("def body(ctx):\n    ctx.set('ignored', 1)\n");
        let names = register_task_from_source("t1447_none", "keep", &source);

        let mut input = cloacina::Context::new();
        input.insert("kept", serde_json::json!(7)).unwrap();
        let out = get_task(&rt, "t1447_none", "keep")
            .execute(input)
            .await
            .unwrap();

        assert_eq!(out.get("kept"), Some(&serde_json::json!(7)));
        assert_eq!(out.get("ignored"), None);
        assert_eq!(
            recorded_calls(&names),
            vec!["success:keep:kept".to_string()]
        );
    }

    /// A body that raises calls `on_failure` one time with the message, and
    /// never `on_success`.
    #[tokio::test]
    #[serial]
    async fn test_body_raising_calls_on_failure_once() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();
        let source = source_with_callbacks("def body(ctx):\n    raise ValueError('no rows')\n");
        let names = register_task_from_source("t1447_raise", "raiser", &source);

        let err = get_task(&rt, "t1447_raise", "raiser")
            .execute(cloacina::Context::new())
            .await
            .expect_err("the body raises");

        assert!(
            err.to_string()
                .contains("Python task execution failed: ValueError: no rows"),
            "{err}"
        );
        assert_eq!(
            recorded_calls(&names),
            vec!["failure:raiser:Python task execution failed: ValueError: no rows".to_string()]
        );
    }

    /// A body that returns a value that is not a context fails the task. On
    /// this path, the task does not call the failure callback.
    #[tokio::test]
    #[serial]
    async fn test_body_returning_a_non_context_fails() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();
        let source = source_with_callbacks("def body(ctx):\n    return 5\n");
        let names = register_task_from_source("t1447_value", "valuer", &source);

        let err = get_task(&rt, "t1447_value", "valuer")
            .execute(cloacina::Context::new())
            .await
            .expect_err("5 is not a context");

        assert!(
            err.to_string().contains("Python task execution failed:"),
            "{err}"
        );
        assert!(recorded_calls(&names).is_empty());
    }

    /// A graph node that raises fails the task with the graph name, and calls
    /// `on_failure` with the same message. The task does not call
    /// `on_success`.
    #[tokio::test]
    #[serial]
    async fn test_graph_failure_calls_on_failure() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();
        let source = source_with_callbacks(
            r#"
g = ComputationGraphBuilder("t1447_failing_graph", graph={"bad": {}})
with g:
    @node
    def bad(ctx):
        raise RuntimeError("node broke")

def body(ctx):
    return ctx
"#,
        );
        let names = register_task_from_source("t1447_graph_fail", "invoker", &source);

        let err = get_task(&rt, "t1447_graph_fail", "invoker")
            .execute(cloacina::Context::new())
            .await
            .expect_err("the graph fails");

        let text = err.to_string();
        assert!(
            text.contains("computation graph 't1447_failing_graph' invocation failed"),
            "{text}"
        );
        assert!(text.contains("node 'bad' failed"), "{text}");
        let calls = recorded_calls(&names);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(
            calls[0].starts_with(
                "failure:invoker:computation graph 't1447_failing_graph' invocation failed"
            ),
            "{calls:?}"
        );
    }

    /// A `post_invocation` that raises fails the task and calls `on_failure`.
    #[tokio::test]
    #[serial]
    async fn test_post_invocation_failure_calls_on_failure() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();
        let source = source_with_callbacks(
            r#"
g = ComputationGraphBuilder("t1447_post_fail_graph", graph={"emit": {}})
with g:
    @node
    def emit(ctx):
        return {"v": 1}

def post(ctx):
    raise KeyError("missing")

def body(ctx):
    return ctx
"#,
        );
        let names = register_task_from_source("t1447_post_fail", "poster", &source);

        let err = get_task(&rt, "t1447_post_fail", "poster")
            .execute(cloacina::Context::new())
            .await
            .expect_err("post_invocation raises");

        assert!(
            err.to_string().contains("post_invocation callback failed"),
            "{err}"
        );
        let calls = recorded_calls(&names);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(
            calls[0].starts_with("failure:poster:post_invocation callback failed"),
            "{calls:?}"
        );
    }

    /// A `post_invocation` that returns `None` keeps the context with the graph
    /// output. `on_success` runs last and sees that context.
    #[tokio::test]
    #[serial]
    async fn test_post_invocation_returning_none_keeps_the_graph_output() {
        Python::initialize();
        let rt = Arc::new(cloacina::Runtime::empty());
        let _scope = ScopedRuntime::new(rt.clone()).unwrap();
        let source = source_with_callbacks(
            r#"
g = ComputationGraphBuilder("t1447_post_none_graph", graph={"emit": {}})
with g:
    @node
    def emit(ctx):
        return {"v": 1}

def post(ctx):
    calls.append("post")

def body(ctx):
    ctx.set("from_body", True)
    return ctx
"#,
        );
        let names = register_task_from_source("t1447_post_none", "keeper", &source);

        let out = get_task(&rt, "t1447_post_none", "keeper")
            .execute(cloacina::Context::new())
            .await
            .unwrap();

        assert_eq!(out.get("emit"), Some(&serde_json::json!({"v": 1})));
        assert_eq!(out.get("from_body"), Some(&serde_json::json!(true)));
        assert_eq!(
            recorded_calls(&names),
            vec![
                "post".to_string(),
                "success:keeper:emit,from_body".to_string()
            ]
        );
    }
}
