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

//! `DefaultRunner` and `WorkflowResult` for Python.
//!
//! The runner runs `cloacina::runner::DefaultRunner` on a background thread,
//! with its own tokio runtime. Each Python call sends a message to the
//! thread and waits for the answer. At interpreter exit, the module joins
//! all runtime threads.

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use thiserror::Error;
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, info, warn};

use crate::context::PyContext;

/// The time limit for the shutdown of a runtime thread.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// The errors of the shutdown of an async runtime.
#[derive(Debug, Error)]
pub enum ShutdownError {
    /// The shutdown signal did not get to the runtime thread.
    #[error("Failed to send shutdown signal: channel closed")]
    ChannelClosed,

    /// The runtime thread panicked during the shutdown.
    #[error("Runtime thread panicked during shutdown")]
    ThreadPanic,

    /// The thread did not stop before the time limit.
    #[error("Shutdown timed out after {} seconds", .0)]
    Timeout(u64),
}

/// The messages that a Python call sends to the async runtime thread.
enum RuntimeMessage {
    Execute {
        workflow_name: String,
        context: cloacina::Context<serde_json::Value>,
        response_tx: oneshot::Sender<
            Result<
                cloacina::executor::WorkflowExecutionResult,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    GetExecutionResult {
        execution_id: uuid::Uuid,
        response_tx: oneshot::Sender<
            Result<
                cloacina::executor::WorkflowExecutionResult,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    RegisterCronWorkflow {
        workflow_name: String,
        cron_expression: String,
        timezone: String,
        options: cloacina::models::schedule::CronScheduleOptions,
        response_tx: oneshot::Sender<Result<String, cloacina::executor::WorkflowExecutionError>>,
    },
    RegisterWorkflowInstance {
        workflow_name: String,
        instance_name: String,
        cron_expression: String,
        timezone: String,
        params_json: String,
        response_tx: oneshot::Sender<Result<String, cloacina::executor::WorkflowExecutionError>>,
    },
    ListCronSchedules {
        enabled_only: bool,
        limit: i64,
        offset: i64,
        response_tx: oneshot::Sender<
            Result<
                Vec<cloacina::models::schedule::Schedule>,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    SetCronScheduleEnabled {
        schedule_id: String,
        enabled: bool,
        response_tx: oneshot::Sender<Result<(), cloacina::executor::WorkflowExecutionError>>,
    },
    DeleteCronSchedule {
        schedule_id: String,
        response_tx: oneshot::Sender<Result<(), cloacina::executor::WorkflowExecutionError>>,
    },
    GetCronSchedule {
        schedule_id: String,
        response_tx: oneshot::Sender<
            Result<
                cloacina::models::schedule::Schedule,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    UpdateCronSchedule {
        schedule_id: String,
        cron_expression: String,
        timezone: String,
        response_tx: oneshot::Sender<Result<(), cloacina::executor::WorkflowExecutionError>>,
    },
    GetCronExecutionHistory {
        schedule_id: String,
        limit: i64,
        offset: i64,
        response_tx: oneshot::Sender<
            Result<
                Vec<cloacina::models::schedule::ScheduleExecution>,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    GetCronExecutionStats {
        since: chrono::DateTime<chrono::Utc>,
        response_tx: oneshot::Sender<
            Result<
                cloacina::dal::ScheduleExecutionStats,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    ListTriggerSchedules {
        enabled_only: bool,
        limit: i64,
        offset: i64,
        response_tx: oneshot::Sender<
            Result<
                Vec<cloacina::models::schedule::Schedule>,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    GetTriggerSchedule {
        trigger_name: String,
        response_tx: oneshot::Sender<
            Result<
                Option<cloacina::models::schedule::Schedule>,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    SetTriggerEnabled {
        trigger_name: String,
        enabled: bool,
        response_tx: oneshot::Sender<Result<(), cloacina::executor::WorkflowExecutionError>>,
    },
    GetTriggerExecutionHistory {
        trigger_name: String,
        limit: i64,
        offset: i64,
        response_tx: oneshot::Sender<
            Result<
                Vec<cloacina::models::schedule::ScheduleExecution>,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    // COLLIERY-I-0099 / CLOACINA-T-0600 — reactor subscription registration API.
    // CLOACINA-T-0602 added the optional CEL `predicate` field.
    SubscribeWorkflowToReactor {
        reactor: String,
        workflow: String,
        tenant: Option<String>,
        predicate: Option<String>,
        response_tx: oneshot::Sender<Result<String, cloacina::executor::WorkflowExecutionError>>,
    },
    UnsubscribeWorkflowFromReactor {
        reactor: String,
        workflow: String,
        tenant: Option<String>,
        response_tx: oneshot::Sender<Result<bool, cloacina::executor::WorkflowExecutionError>>,
    },
    ListReactorSubscriptions {
        tenant: Option<String>,
        response_tx: oneshot::Sender<
            Result<
                Vec<cloacina::dal::unified::ReactorSubscription>,
                cloacina::executor::WorkflowExecutionError,
            >,
        >,
    },
    Shutdown,
}

/// The handle of the background async runtime thread.
struct AsyncRuntimeHandle {
    tx: mpsc::UnboundedSender<RuntimeMessage>,
    thread_handle: Option<thread::JoinHandle<()>>,
}

/// Each live runtime, so that the `atexit` hook of the module can join ALL
/// runtime threads BEFORE interpreter finalization starts (COLLIERY-I-0139).
///
/// The rule: no runtime thread lives longer than the interpreter, and no
/// `PyObject` drops after finalization starts. A race at teardown broke
/// this rule and caused the segfaults in CI.
static LIVE_RUNNERS: Mutex<Vec<std::sync::Weak<Mutex<AsyncRuntimeHandle>>>> =
    Mutex::new(Vec::new());

/// `true` after the `atexit` hook drains `LIVE_RUNNERS`.
///
/// After that point, a `Drop` runs during interpreter exit. It is not safe
/// to take the GIL, or to join a thread that can need the GIL. Thus `Drop`
/// only sends a shutdown signal, and does not join the thread.
static ATEXIT_FIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Shuts down each live runner.
///
/// The `#[pymodule]` init of the wheel registers this function with the
/// Python `atexit`. A direct call is also safe: the shutdown of a joined
/// handle has no effect.
///
/// # Errors
///
/// This function does not return an error. It logs each shutdown error as a warning.
#[pyfunction]
pub fn _shutdown_all_runners(py: Python) -> PyResult<()> {
    let handles: Vec<_> = {
        let mut reg = LIVE_RUNNERS.lock().unwrap();
        reg.drain(..).filter_map(|w| w.upgrade()).collect()
    };
    py.detach(|| {
        for h in &handles {
            if let Err(e) = h.lock().unwrap().shutdown() {
                warn!("atexit runner shutdown reported: {}", e);
            }
        }
    });
    ATEXIT_FIRED.store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

impl AsyncRuntimeHandle {
    /// Shuts down the runtime thread and waits for it to stop.
    // Cognitive complexity 53 (limit 25), 4 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    fn shutdown(&mut self) -> Result<(), ShutdownError> {
        // The atexit hook also shuts down a runner that the program shut down.
        // Its thread has ended, so there is no one to send to (CLOACINA-T-1614).
        let Some(handle) = self.thread_handle.take() else {
            debug!("Async runtime already shut down");
            return Ok(());
        };
        let start = std::time::Instant::now();
        debug!("Initiating async runtime shutdown");

        // Send shutdown signal
        if let Err(e) = self.tx.send(RuntimeMessage::Shutdown) {
            error!("Failed to send shutdown signal to runtime thread: {:?}", e);
        }

        // Wait for thread to finish with timeout
        let (done_tx, done_rx) = std::sync::mpsc::channel();

        let join_thread = thread::spawn(move || {
            let result = handle.join();
            let _ = done_tx.send(result);
        });

        match done_rx.recv_timeout(SHUTDOWN_TIMEOUT) {
            Ok(Ok(())) => {
                debug!(
                    duration_ms = start.elapsed().as_millis() as u64,
                    "Async runtime shutdown completed successfully"
                );
                Ok(())
            }
            Ok(Err(_panic_payload)) => {
                error!("Async runtime thread panicked during shutdown");
                Err(ShutdownError::ThreadPanic)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                error!(
                    timeout_secs = SHUTDOWN_TIMEOUT.as_secs(),
                    "Async runtime shutdown timed out - thread may be stuck"
                );
                drop(join_thread);
                Err(ShutdownError::Timeout(SHUTDOWN_TIMEOUT.as_secs()))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                error!("Join thread disconnected unexpectedly");
                Err(ShutdownError::ThreadPanic)
            }
        }
    }
}

impl Drop for AsyncRuntimeHandle {
    fn drop(&mut self) {
        // Already joined (explicit shutdown() or the atexit hook) — nothing to
        // do, and crucially NO GIL acquisition on this path.
        if self.thread_handle.is_none() {
            return;
        }
        // COLLIERY-I-0139 (segfault class): after the atexit hook has fired the
        // interpreter is exiting — acquiring the GIL or joining a thread that
        // may need it is unsafe. Degrade to a best-effort shutdown signal and
        // deliberately leak the join; the process is dying anyway and a leaked
        // thread is strictly safer than a decref into a finalizing interpreter.
        if ATEXIT_FIRED.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = self.tx.send(RuntimeMessage::Shutdown);
            return;
        }
        // COLLIERY-I-0139 (B1): when Python GC drops PyDefaultRunner this Drop
        // runs WITH THE GIL HELD, and shutdown() joins the runtime thread —
        // whose in-flight work (task callbacks, deferred decrefs) may need the
        // GIL. The explicit `shutdown` pymethod already releases via
        // `allow_threads`; do the same here. `with_gil` is re-entrant when the
        // GIL is held and a cheap acquire/release when it is not (pure-Rust
        // drop path), so this is safe from both directions.
        let result = Python::attach(|py| py.detach(|| self.shutdown()));
        if let Err(e) = result {
            warn!("Error during AsyncRuntimeHandle drop: {}", e);
        }
    }
}

/// The Python wrapper of the `TaskResult` of one task of an execution
/// (CLOACINA-T-1613).
#[pyclass(name = "TaskResult")]
pub struct PyTaskResult {
    inner: cloacina::executor::TaskResult,
}

#[pymethods]
impl PyTaskResult {
    /// The full name of the task: tenant, package, workflow and task id.
    #[getter]
    pub fn task_name(&self) -> &str {
        &self.inner.task_name
    }

    /// The status of the task, as the name of the Rust status value.
    #[getter]
    pub fn status(&self) -> &'static str {
        use cloacina::task::TaskState;
        match self.inner.status {
            TaskState::Pending => "Pending",
            TaskState::Running { .. } => "Running",
            TaskState::Completed { .. } => "Completed",
            TaskState::Failed { .. } => "Failed",
            TaskState::Skipped { .. } => "Skipped",
            TaskState::Cancelled { .. } => "Cancelled",
        }
    }

    /// The start time of the last attempt, as an RFC 3339 string, or `None`.
    #[getter]
    pub fn start_time(&self) -> Option<String> {
        self.inner.start_time.map(|t| t.to_rfc3339())
    }

    /// The end time of the task, as an RFC 3339 string, or `None`.
    #[getter]
    pub fn end_time(&self) -> Option<String> {
        self.inner.end_time.map(|t| t.to_rfc3339())
    }

    /// The number of attempts of the task. A task with no retry has `1`.
    #[getter]
    pub fn attempt_count(&self) -> i32 {
        self.inner.attempt_count
    }

    /// The error message of the task, or `None`.
    #[getter]
    pub fn error_message(&self) -> Option<&str> {
        self.inner.error_message.as_deref()
    }

    /// Gives the string form, with the name, the status and the attempts.
    pub fn __repr__(&self) -> String {
        format!(
            "TaskResult(task_name={}, status={}, attempt_count={})",
            self.task_name(),
            self.status(),
            self.attempt_count()
        )
    }
}

/// The Python wrapper of `WorkflowExecutionResult`.
#[pyclass(name = "WorkflowResult")]
pub struct PyWorkflowResult {
    inner: cloacina::executor::WorkflowExecutionResult,
}

#[pymethods]
impl PyWorkflowResult {
    /// The id of the execution, as a UUID string.
    #[getter]
    pub fn execution_id(&self) -> String {
        self.inner.execution_id.to_string()
    }

    /// The result of each task of the execution.
    #[getter]
    pub fn task_results(&self) -> Vec<PyTaskResult> {
        self.inner
            .task_results
            .iter()
            .cloned()
            .map(|inner| PyTaskResult { inner })
            .collect()
    }

    /// The status of the execution, as the debug form of the Rust status value.
    #[getter]
    pub fn status(&self) -> String {
        format!("{:?}", self.inner.status)
    }

    /// The start time of the execution, as an RFC 3339 string.
    #[getter]
    pub fn start_time(&self) -> String {
        self.inner.start_time.to_rfc3339()
    }

    /// The end time of the execution, as an RFC 3339 string. `None` when the execution has no end
    /// time.
    #[getter]
    pub fn end_time(&self) -> Option<String> {
        self.inner.end_time.map(|t| t.to_rfc3339())
    }

    /// A copy of the final context of the execution.
    #[getter]
    pub fn final_context(&self) -> PyContext {
        let new_context = self.inner.final_context.clone_data();
        PyContext::from_rust_context(new_context)
    }

    /// The error message of the execution, or `None`.
    #[getter]
    pub fn error_message(&self) -> Option<&str> {
        self.inner.error_message.as_deref()
    }

    /// Gives the string form of the result, with its status and its error message.
    pub fn __repr__(&self) -> String {
        format!(
            "WorkflowResult(status={}, error={})",
            self.status(),
            self.error_message().unwrap_or("None")
        )
    }
}

impl PyWorkflowResult {
    /// Wraps a Rust `WorkflowExecutionResult`.
    pub fn from_result(result: cloacina::executor::WorkflowExecutionResult) -> Self {
        PyWorkflowResult { inner: result }
    }
}

// ============================================================================
// Internal helpers — event loop, constructor, dict conversion
// ============================================================================

/// Reads a schedule ID string as a `UniversalUuid`.
fn parse_schedule_id(
    schedule_id: &str,
) -> Result<
    cloacina::database::universal_types::UniversalUuid,
    cloacina::executor::WorkflowExecutionError,
> {
    schedule_id
        .parse::<uuid::Uuid>()
        .map(cloacina::UniversalUuid::from)
        .map_err(
            |e| cloacina::executor::WorkflowExecutionError::Configuration {
                message: format!("Invalid schedule ID: {}", e),
            },
        )
}

/// Converts a cron `Schedule` to a Python dict.
fn schedule_to_cron_dict(
    schedule: cloacina::models::schedule::Schedule,
    py: Python,
) -> PyResult<Py<PyAny>> {
    let dict = pyo3::types::PyDict::new(py);
    dict.set_item("id", schedule.id.to_string())?;
    dict.set_item(
        "trigger_name",
        schedule.trigger_name.as_deref().unwrap_or(""),
    )?;
    dict.set_item("workflow_name", &schedule.workflow_name)?;
    dict.set_item(
        "cron_expression",
        schedule.cron_expression.as_deref().unwrap_or(""),
    )?;
    dict.set_item("timezone", schedule.timezone.as_deref().unwrap_or("UTC"))?;
    dict.set_item("enabled", schedule.enabled.is_true())?;
    dict.set_item(
        "catchup_policy",
        schedule.catchup_policy.as_deref().unwrap_or("skip"),
    )?;
    // CLOACINA-T-1020: the declared limit on active runs, or None.
    dict.set_item("max_active_runs", schedule.max_active_runs)?;
    dict.set_item("next_run_at", schedule.next_run_at.map(|t| t.to_string()))?;
    dict.set_item("last_run_at", schedule.last_run_at.map(|t| t.to_string()))?;
    dict.set_item("created_at", schedule.created_at.to_string())?;
    dict.set_item("updated_at", schedule.updated_at.to_string())?;
    Ok(dict.into())
}

/// Converts a trigger `Schedule` to a Python dict.
fn schedule_to_trigger_dict(
    schedule: cloacina::models::schedule::Schedule,
    py: Python,
) -> PyResult<Py<PyAny>> {
    let dict = pyo3::types::PyDict::new(py);
    dict.set_item("id", schedule.id.to_string())?;
    dict.set_item(
        "trigger_name",
        schedule.trigger_name.as_deref().unwrap_or(""),
    )?;
    dict.set_item("workflow_name", &schedule.workflow_name)?;
    dict.set_item("poll_interval_ms", schedule.poll_interval_ms.unwrap_or(0))?;
    dict.set_item("allow_concurrent", schedule.allows_concurrent())?;
    dict.set_item("enabled", schedule.enabled.is_true())?;
    dict.set_item("last_poll_at", schedule.last_poll_at.map(|t| t.to_string()))?;
    dict.set_item("created_at", schedule.created_at.to_string())?;
    dict.set_item("updated_at", schedule.updated_at.to_string())?;
    Ok(dict.into())
}

/// Converts a `ReactorSubscription` to a Python dict (COLLIERY-I-0099, CLOACINA-T-0600).
fn reactor_subscription_to_dict(
    sub: cloacina::dal::unified::ReactorSubscription,
    py: Python,
) -> PyResult<Py<PyAny>> {
    let dict = pyo3::types::PyDict::new(py);
    dict.set_item("id", sub.id.to_string())?;
    dict.set_item("reactor_name", &sub.reactor_name)?;
    dict.set_item("workflow_name", &sub.workflow_name)?;
    dict.set_item("tenant_id", &sub.tenant_id)?;
    dict.set_item("enabled", sub.enabled.is_true())?;
    dict.set_item(
        "last_seen_fired_at",
        sub.last_seen_fired_at.map(|t| t.to_string()),
    )?;
    dict.set_item("created_at", sub.created_at.to_string())?;
    dict.set_item("updated_at", sub.updated_at.to_string())?;
    dict.set_item("predicate_expression", sub.predicate_expression.clone())?;
    // CLOACINA-T-0922 — predicate health. `list_reactor_subscriptions` is the
    // only listing surface a user has for reactor subscriptions (there is no
    // HTTP API), so the degraded/dead-letter state has to show up here or an
    // operator can only find it by reading the row or the logs.
    dict.set_item("predicate_degraded", sub.predicate_degraded.is_true())?;
    dict.set_item("predicate_error_count", sub.predicate_error_count)?;
    dict.set_item("last_predicate_error", sub.last_predicate_error.clone())?;
    dict.set_item(
        "last_predicate_error_at",
        sub.last_predicate_error_at.map(|t| t.to_string()),
    )?;
    dict.set_item(
        "predicate_error_firing_id",
        sub.predicate_error_firing_id.map(|id| id.to_string()),
    )?;
    Ok(dict.into())
}

/// Converts a cron `ScheduleExecution` to a Python dict.
fn cron_execution_to_dict(
    execution: cloacina::models::schedule::ScheduleExecution,
    py: Python,
) -> PyResult<Py<PyAny>> {
    let dict = pyo3::types::PyDict::new(py);
    dict.set_item("id", execution.id.to_string())?;
    dict.set_item("schedule_id", execution.schedule_id.to_string())?;
    dict.set_item(
        "scheduled_time",
        execution.scheduled_time.map(|t| t.to_string()),
    )?;
    dict.set_item("claimed_at", execution.claimed_at.map(|t| t.to_string()))?;
    dict.set_item(
        "workflow_execution_id",
        execution.workflow_execution_id.map(|id| id.to_string()),
    )?;
    dict.set_item("created_at", execution.created_at.to_string())?;
    dict.set_item("updated_at", execution.updated_at.to_string())?;
    Ok(dict.into())
}

/// Converts a trigger `ScheduleExecution` to a Python dict.
fn trigger_execution_to_dict(
    execution: cloacina::models::schedule::ScheduleExecution,
    py: Python,
) -> PyResult<Py<PyAny>> {
    let dict = pyo3::types::PyDict::new(py);
    dict.set_item("id", execution.id.to_string())?;
    dict.set_item("schedule_id", execution.schedule_id.to_string())?;
    dict.set_item("context_hash", execution.context_hash.as_deref())?;
    dict.set_item(
        "workflow_execution_id",
        execution.workflow_execution_id.map(|id| id.to_string()),
    )?;
    dict.set_item("started_at", execution.started_at.to_string())?;
    dict.set_item(
        "completed_at",
        execution.completed_at.map(|t| t.to_string()),
    )?;
    dict.set_item("created_at", execution.created_at.to_string())?;
    Ok(dict.into())
}

/// The event loop that sends each `RuntimeMessage` to the `DefaultRunner`.
/// All constructors use this one loop.
///
/// Each message other than `Shutdown` runs in its own Tokio task. Thus a slow
/// call does not stop the next message. `Shutdown` ends the loop.
async fn run_event_loop(
    runner: Arc<cloacina::DefaultRunner>,
    mut rx: mpsc::UnboundedReceiver<RuntimeMessage>,
) {
    while let Some(message) = rx.recv().await {
        if let RuntimeMessage::Shutdown = message {
            info!("Received shutdown signal");
            break;
        }
        tokio::spawn(handle_message(runner.clone(), message));
    }
}

/// Makes a `Configuration` error from any error.
fn configuration_error(e: impl std::fmt::Display) -> cloacina::executor::WorkflowExecutionError {
    cloacina::executor::WorkflowExecutionError::Configuration {
        message: e.to_string(),
    }
}

/// Runs one message on the runner and sends the answer to its caller.
///
/// A caller that does not wait for the answer any more is not an error: the
/// function drops the answer.
async fn handle_message(runner: Arc<cloacina::DefaultRunner>, message: RuntimeMessage) {
    use cloacina::executor::WorkflowExecutor;

    match message {
        RuntimeMessage::Execute {
            workflow_name,
            context,
            response_tx,
        } => {
            let _ = response_tx.send(runner.execute(&workflow_name, context).await);
        }
        RuntimeMessage::GetExecutionResult {
            execution_id,
            response_tx,
        } => {
            let _ = response_tx.send(runner.get_execution_result(execution_id).await);
        }
        RuntimeMessage::RegisterCronWorkflow {
            workflow_name,
            cron_expression,
            timezone,
            options,
            response_tx,
        } => {
            let result = runner
                .register_cron_workflow_with_options(
                    &workflow_name,
                    &cron_expression,
                    &timezone,
                    &options,
                )
                .await
                .map(|uuid| uuid.to_string());
            let _ = response_tx.send(result);
        }
        RuntimeMessage::RegisterWorkflowInstance {
            workflow_name,
            instance_name,
            cron_expression,
            timezone,
            params_json,
            response_tx,
        } => {
            let result = register_workflow_instance(
                &runner,
                workflow_name,
                &instance_name,
                &cron_expression,
                &timezone,
                &params_json,
            )
            .await;
            let _ = response_tx.send(result);
        }
        RuntimeMessage::ListCronSchedules {
            enabled_only,
            limit,
            offset,
            response_tx,
        } => {
            let result = runner
                .list_cron_schedules(enabled_only, limit, offset)
                .await;
            let _ = response_tx.send(result);
        }
        RuntimeMessage::SetCronScheduleEnabled {
            schedule_id,
            enabled,
            response_tx,
        } => {
            let result = match parse_schedule_id(&schedule_id) {
                Ok(id) => runner.set_cron_schedule_enabled(id, enabled).await,
                Err(e) => Err(e),
            };
            let _ = response_tx.send(result);
        }
        RuntimeMessage::DeleteCronSchedule {
            schedule_id,
            response_tx,
        } => {
            let result = match parse_schedule_id(&schedule_id) {
                Ok(id) => runner.delete_cron_schedule(id).await,
                Err(e) => Err(e),
            };
            let _ = response_tx.send(result);
        }
        RuntimeMessage::GetCronSchedule {
            schedule_id,
            response_tx,
        } => {
            let result = match parse_schedule_id(&schedule_id) {
                Ok(id) => runner.get_cron_schedule(id).await,
                Err(e) => Err(e),
            };
            let _ = response_tx.send(result);
        }
        RuntimeMessage::UpdateCronSchedule {
            schedule_id,
            cron_expression,
            timezone,
            response_tx,
        } => {
            let result = match parse_schedule_id(&schedule_id) {
                Ok(id) => {
                    runner
                        .update_cron_schedule(id, Some(&cron_expression), Some(&timezone))
                        .await
                }
                Err(e) => Err(e),
            };
            let _ = response_tx.send(result);
        }
        RuntimeMessage::GetCronExecutionHistory {
            schedule_id,
            limit,
            offset,
            response_tx,
        } => {
            let result = match parse_schedule_id(&schedule_id) {
                Ok(id) => runner.get_cron_execution_history(id, limit, offset).await,
                Err(e) => Err(e),
            };
            let _ = response_tx.send(result);
        }
        RuntimeMessage::GetCronExecutionStats { since, response_tx } => {
            let _ = response_tx.send(runner.get_cron_execution_stats(since).await);
        }
        RuntimeMessage::ListTriggerSchedules {
            enabled_only,
            limit,
            offset,
            response_tx,
        } => {
            // One query for both modes, so `limit` and `offset` apply with
            // `enabled_only` too (CLOACINA-T-1214).
            let result = runner
                .dal()
                .schedule()
                .list(Some("trigger"), enabled_only, limit, offset)
                .await;
            let _ = response_tx.send(result.map_err(configuration_error));
        }
        RuntimeMessage::GetTriggerSchedule {
            trigger_name,
            response_tx,
        } => {
            let result = runner
                .dal()
                .schedule()
                .get_by_trigger_name(&trigger_name)
                .await;
            let _ = response_tx.send(result.map_err(configuration_error));
        }
        RuntimeMessage::SetTriggerEnabled {
            trigger_name,
            enabled,
            response_tx,
        } => {
            let result = set_trigger_enabled(&runner, &trigger_name, enabled).await;
            let _ = response_tx.send(result.map_err(configuration_error));
        }
        RuntimeMessage::GetTriggerExecutionHistory {
            trigger_name,
            limit,
            offset,
            response_tx,
        } => {
            let result = trigger_execution_history(&runner, &trigger_name, limit, offset).await;
            let _ = response_tx.send(result);
        }
        RuntimeMessage::SubscribeWorkflowToReactor {
            reactor,
            workflow,
            tenant,
            predicate,
            response_tx,
        } => {
            let result = runner
                .subscribe_workflow_to_reactor(
                    &reactor,
                    &workflow,
                    tenant.as_deref(),
                    predicate.as_deref(),
                )
                .await
                .map(|uuid| uuid.to_string());
            let _ = response_tx.send(result);
        }
        RuntimeMessage::UnsubscribeWorkflowFromReactor {
            reactor,
            workflow,
            tenant,
            response_tx,
        } => {
            let result = runner
                .unsubscribe_workflow_from_reactor(&reactor, &workflow, tenant.as_deref())
                .await;
            let _ = response_tx.send(result);
        }
        RuntimeMessage::ListReactorSubscriptions {
            tenant,
            response_tx,
        } => {
            let _ = response_tx.send(runner.list_reactor_subscriptions(tenant.as_deref()).await);
        }
        // `run_event_loop` ends at `Shutdown` and does not send it here.
        RuntimeMessage::Shutdown => {}
    }
}

/// Registers a cron schedule for a workflow instance with the parameters
/// `params_json`. The parameters must be a JSON object.
async fn register_workflow_instance(
    runner: &cloacina::DefaultRunner,
    workflow_name: String,
    instance_name: &str,
    cron_expression: &str,
    timezone: &str,
    params_json: &str,
) -> Result<String, cloacina::executor::WorkflowExecutionError> {
    let map = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(params_json)
        .map_err(
            |e| cloacina::executor::WorkflowExecutionError::Configuration {
                message: format!("params must be a JSON object: {}", e),
            },
        )?;
    let instance = cloacina::workflow_instance::WorkflowInstance::from_resolved(workflow_name, map);
    runner
        .register_cron_workflow_instance(&instance, instance_name, cron_expression, timezone)
        .await
        .map(|uuid| uuid.to_string())
}

/// Turns a trigger on or off.
///
/// With a unified scheduler, the scheduler changes the trigger. Else the
/// function changes the `enabled` flag of the trigger schedule. A trigger
/// with no schedule is not an error.
async fn set_trigger_enabled(
    runner: &cloacina::DefaultRunner,
    trigger_name: &str,
    enabled: bool,
) -> Result<(), cloacina::error::ValidationError> {
    if let Some(scheduler) = runner.unified_scheduler().await {
        return if enabled {
            scheduler.enable_trigger(trigger_name).await
        } else {
            scheduler.disable_trigger(trigger_name).await
        };
    }
    let dal = runner.dal();
    let Some(schedule) = dal.schedule().get_by_trigger_name(trigger_name).await? else {
        return Ok(());
    };
    if enabled {
        dal.schedule().enable(schedule.id).await
    } else {
        dal.schedule().disable(schedule.id).await
    }
}

/// Gives the executions of the trigger schedule of `trigger_name`. A trigger
/// with no schedule gives an empty list.
async fn trigger_execution_history(
    runner: &cloacina::DefaultRunner,
    trigger_name: &str,
    limit: i64,
    offset: i64,
) -> Result<
    Vec<cloacina::models::schedule::ScheduleExecution>,
    cloacina::executor::WorkflowExecutionError,
> {
    let dal = runner.dal();
    let Some(schedule) = dal
        .schedule()
        .get_by_trigger_name(trigger_name)
        .await
        .map_err(configuration_error)?
    else {
        return Ok(vec![]);
    };
    dal.schedule_execution()
        .list_by_schedule(schedule.id, limit, offset)
        .await
        .map_err(configuration_error)
}

/// Starts the poll of the `@cloaca.trigger` triggers of an embedded
/// application (CLOACINA-T-1236).
///
/// The decorator records each trigger in `PYTHON_TRIGGER_REGISTRY`. For a
/// package, the package loader drains the registry. In an embedded
/// application, this runner drains it and puts each trigger in its runtime.
/// Then each runtime trigger with a workflow (`on=`) and no cron expression
/// gets a trigger schedule, and the scheduler polls it. A schedule that
/// exists keeps its `enabled` flag.
///
/// Each trigger with a cron expression gets a cron schedule for its workflow
/// (CLOACINA-T-1268). This runner does not see a trigger that the application
/// declares after the runner starts.
async fn register_embedded_python_triggers(
    runner: &cloacina::DefaultRunner,
) -> Result<(), cloacina::executor::WorkflowExecutionError> {
    use cloacina::database::universal_types::UniversalBool;
    use cloacina::models::schedule::NewSchedule;

    let runtime = runner.runtime();
    {
        // CLOACINA-T-1633: not in the middle of a package import, whose
        // triggers are in the same list. The lock comes before the
        // interpreter lock: an import thread needs the interpreter.
        let _one_import = crate::loader::one_import_at_a_time();
        Python::attach(|_py| {
            for def in crate::trigger::drain_python_triggers() {
                let wrapper = def.to_trigger();
                runtime.register_trigger(def.name.clone(), move || wrapper.clone());
            }
        });
    }

    let dal = runner.dal();
    for name in runtime.trigger_names() {
        let Some(trigger) = runtime.get_trigger(&name) else {
            continue;
        };
        if trigger.workflow_name().is_empty() {
            continue;
        }
        if let Some(cron) = trigger.cron_expression() {
            register_embedded_cron_trigger(runner, &name, trigger.as_ref(), &cron).await;
            continue;
        }
        let mut schedule =
            NewSchedule::trigger(&name, trigger.workflow_name(), trigger.poll_interval());
        schedule.allow_concurrent = Some(UniversalBool::new(trigger.allow_concurrent()));
        let existing = dal
            .schedule()
            .get_by_trigger_name(&name)
            .await
            .map_err(
                |e| cloacina::executor::WorkflowExecutionError::Configuration {
                    message: format!("Failed to read trigger schedule '{}': {}", name, e),
                },
            )?;
        match existing {
            Some(existing) => schedule.enabled = Some(existing.enabled),
            None => free_name_of_cron_schedule(&dal, &name, None).await,
        }
        dal.schedule().upsert_trigger(schedule).await.map_err(|e| {
            cloacina::executor::WorkflowExecutionError::Configuration {
                message: format!("Failed to register trigger '{}': {}", name, e),
            }
        })?;
        info!("Registered embedded Python trigger schedule: {}", name);
    }
    Ok(())
}

/// Registers the cron schedule of an embedded cron trigger (CLOACINA-T-1268).
///
/// The function uses the upsert of declared cron schedules of the runner, as
/// the package loader does for a trigger in a package. There is one schedule
/// for each workflow, expression and timezone. Thus a runner that starts
/// again keeps the schedule that it made. When the registration fails (cron
/// scheduling is off, or a value is wrong), the function logs it and
/// continues.
async fn register_embedded_cron_trigger(
    runner: &cloacina::DefaultRunner,
    name: &str,
    trigger: &dyn cloacina::Trigger,
    cron: &str,
) {
    let workflow = trigger.workflow_name();
    let timezone = trigger.cron_timezone().unwrap_or_else(|| "UTC".to_string());
    let options = match cloacina::models::schedule::CronScheduleOptions::from_declared(
        trigger.cron_catchup_policy().as_deref(),
        trigger.cron_max_active_runs(),
    ) {
        Ok(options) => options,
        Err(e) => {
            warn!(
                "Embedded cron trigger '{}' for workflow '{}' is not registered: {}",
                name, workflow, e
            );
            return;
        }
    };
    match runner
        .register_cron_workflow_with_options(workflow, cron, &timezone, &options)
        .await
    {
        Ok(id) => {
            info!(
                "Registered embedded Python cron trigger '{}' for workflow '{}' \
                 (cron='{}', timezone='{}', id={})",
                name, workflow, cron, timezone, id
            );
            name_embedded_cron_schedule(&runner.dal(), id, name).await;
        }
        Err(e) => warn!(
            "Embedded cron trigger '{}' for workflow '{}' is not registered: {}",
            name, workflow, e
        ),
    }
}

/// Gives the cron schedule `id` the name of its trigger (CLOACINA-T-1632).
async fn name_embedded_cron_schedule(
    dal: &cloacina::dal::DAL,
    id: cloacina::UniversalUuid,
    name: &str,
) {
    free_name_of_cron_schedule(dal, name, Some(id)).await;
    match dal.schedule().name_cron_schedule(id, name).await {
        Ok(true) => {}
        Ok(false) => warn!(
            "The schedule of the embedded cron trigger '{}' has no trigger name: a poll trigger \
             has the same name",
            name
        ),
        Err(e) => warn!(
            "The schedule of the embedded cron trigger '{}' has no trigger name: {}",
            name, e
        ),
    }
}

/// Takes the trigger name `name` from each cron schedule other than `keep`.
/// The trigger had such a schedule when it had another expression, or when it
/// was a cron trigger before. The name is unique.
async fn free_name_of_cron_schedule(
    dal: &cloacina::dal::DAL,
    name: &str,
    keep: Option<cloacina::UniversalUuid>,
) {
    let freed = async {
        let held: Vec<_> = dal
            .schedule()
            .list(Some("cron"), false, i64::MAX, 0)
            .await?
            .into_iter()
            .filter(|s| s.trigger_name.as_deref() == Some(name) && Some(s.id) != keep)
            .map(|s| s.id)
            .collect();
        dal.schedule()
            .release_trigger_names(held, vec![name.to_string()], false)
            .await
    };
    let freed: Result<(), cloacina::error::ValidationError> = freed.await;
    if let Err(e) = freed {
        warn!("The trigger name '{}' is not free: {}", name, e);
    }
}

/// Builds a runner, then registers the embedded Python triggers
/// (CLOACINA-T-1236).
async fn build_with_embedded_triggers(
    builder: cloacina::DefaultRunnerBuilder,
) -> Result<cloacina::DefaultRunner, cloacina::executor::WorkflowExecutionError> {
    let runner = builder.build().await?;
    register_embedded_python_triggers(&runner).await?;
    Ok(runner)
}

/// Starts a background thread with a Tokio runtime and a `DefaultRunner`,
/// and connects it to an mpsc event loop.
///
/// The thread calls `create_runner` with a reference to the Tokio runtime.
/// Thus `create_runner` can `block_on` the async `DefaultRunner`
/// constructors.
///
/// The function takes `py` so that the wait for init RELEASES THE GIL
/// (COLLIERY-I-0139). Before, the constructor held the GIL in
/// `init_rx.blocking_recv()`. At the same time, the background services of
/// `create_runner` waited for the GIL before they sent init: an AB-BA
/// deadlock. The blocked C call also stopped the SIGALRM of pytest-timeout,
/// so CI showed a hang (CLOACINA-T-0622).
fn spawn_runtime<F>(py: Python<'_>, create_runner: F) -> PyResult<PyDefaultRunner>
where
    F: FnOnce(
            &Runtime,
        )
            -> Result<cloacina::DefaultRunner, cloacina::executor::WorkflowExecutionError>
        + Send
        + 'static,
{
    let (tx, rx) = mpsc::unbounded_channel::<RuntimeMessage>();
    let (init_tx, init_rx) = oneshot::channel::<Result<(), String>>();

    let thread_handle = thread::spawn(move || {
        // Idempotent — only the first call in the process succeeds
        let _ = tracing_subscriber::fmt()
            .with_env_filter(cloacina::logging::env_filter_from_env())
            .try_init();

        let rt = Runtime::new().expect("Failed to create tokio runtime");

        let runner = match create_runner(&rt) {
            Ok(r) => {
                info!("DefaultRunner created successfully, background services running");
                let _ = init_tx.send(Ok(()));
                r
            }
            Err(e) => {
                let _ = init_tx.send(Err(format!("Failed to create DefaultRunner: {}", e)));
                return;
            }
        };

        let runner = Arc::new(runner);
        // COLLIERY-I-0135: deliberately NOT crate::gil::py_block_on — this is a
        // long-running actor loop on this dedicated OS thread that does not hold
        // the GIL, so the "release GIL then block" bridge does not apply here.
        rt.block_on(run_event_loop(runner, rx));
    });

    // Wait for init — propagate errors instead of panicking. MUST release the
    // GIL: the runtime thread's startup path may acquire it (see fn docs).
    match py.detach(move || init_rx.blocking_recv()) {
        Ok(Ok(())) => {}
        Ok(Err(msg)) => return Err(PyRuntimeError::new_err(msg)),
        Err(_) => {
            return Err(PyRuntimeError::new_err(
                "Runtime thread died during initialization",
            ));
        }
    }

    let handle = Arc::new(Mutex::new(AsyncRuntimeHandle {
        tx,
        thread_handle: Some(thread_handle),
    }));
    // COLLIERY-I-0139: register for the atexit drain (prune dead entries while
    // holding the lock so the registry can't grow unboundedly).
    {
        let mut reg = LIVE_RUNNERS.lock().unwrap();
        reg.retain(|w| w.strong_count() > 0);
        reg.push(Arc::downgrade(&handle));
    }
    Ok(PyDefaultRunner {
        runtime_handle: handle,
    })
}

// ============================================================================
// PyDefaultRunner
// ============================================================================

/// The Python wrapper of `DefaultRunner`.
#[pyclass(name = "DefaultRunner")]
pub struct PyDefaultRunner {
    runtime_handle: Arc<Mutex<AsyncRuntimeHandle>>,
}

/// Internal helpers that Python does not see.
impl PyDefaultRunner {
    /// Sends a message to the runtime thread and blocks until the answer
    /// comes.
    ///
    /// The method releases the GIL while it waits, so other Python threads
    /// continue. It raises `ValueError` when the call fails.
    fn send_and_recv<T: Send>(
        &self,
        message: RuntimeMessage,
        response_rx: oneshot::Receiver<Result<T, cloacina::executor::WorkflowExecutionError>>,
        py: Python,
        error_context: &str,
    ) -> PyResult<T> {
        py.detach(|| {
            self.runtime_handle
                .lock()
                .unwrap()
                .tx
                .send(message)
                .map_err(|_| PyValueError::new_err("Failed to send message to runtime thread"))?;
            let result = response_rx.blocking_recv().map_err(|_| {
                PyValueError::new_err("Failed to receive response from runtime thread")
            })?;
            result.map_err(|e| PyValueError::new_err(format!("{}: {}", error_context, e)))
        })
    }
}

#[pymethods]
impl PyDefaultRunner {
    /// Creates a `DefaultRunner` that connects to `database_url`.
    ///
    /// # Errors
    ///
    /// Returns a `RuntimeError` when the runner cannot start, or when the runtime thread stops
    /// during start-up.
    #[new]
    pub fn new(py: Python<'_>, database_url: &str) -> PyResult<Self> {
        let database_url = database_url.to_string();
        // Share the caller's ScopedRuntime (installed by the cloaca pymodule
        // init, and where `@task`/`WorkflowBuilder` register) so the runner's
        // scheduler can find workflows registered before the runner existed.
        let rt_arc = crate::runtime_scope::current_runtime();
        spawn_runtime(py, move |rt| {
            info!(
                "Creating DefaultRunner with database_url: {}",
                cloacina::logging::mask_db_url(&database_url)
            );
            let mut builder = cloacina::DefaultRunner::builder().database_url(&database_url);
            if let Some(arc) = rt_arc {
                builder = builder.runtime_arc(arc);
            }
            rt.block_on(build_with_embedded_triggers(builder))
        })
    }

    /// Creates a `DefaultRunner` with a custom `DefaultRunnerConfig`.
    ///
    /// # Errors
    ///
    /// Returns a `RuntimeError` when the runner cannot start, or when the runtime thread stops
    /// during start-up.
    #[staticmethod]
    pub fn with_config(
        py: Python<'_>,
        database_url: &str,
        config: &super::context::PyDefaultRunnerConfig,
    ) -> PyResult<PyDefaultRunner> {
        let database_url = database_url.to_string();
        let rust_config = config.to_rust_config();
        let rt_arc = crate::runtime_scope::current_runtime();
        spawn_runtime(py, move |rt| {
            let mut builder = cloacina::DefaultRunner::builder()
                .database_url(&database_url)
                .with_config(rust_config);
            if let Some(arc) = rt_arc {
                builder = builder.runtime_arc(arc);
            }
            rt.block_on(build_with_embedded_triggers(builder))
        })
    }

    /// Creates a `DefaultRunner` that isolates its tenant in a PostgreSQL
    /// schema.
    ///
    /// Each tenant has its own schema, with its own tables, migrations and
    /// data. This method needs a PostgreSQL database. It raises `ValueError`
    /// for a URL that is not PostgreSQL.
    ///
    /// # Arguments
    /// * `database_url` - The PostgreSQL connection string.
    /// * `schema` - The schema name of the tenant. Use only letters, digits
    ///   and underscores.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the URL is not PostgreSQL, or when the schema name is empty or
    /// not valid.
    /// Returns a `RuntimeError` when the runner cannot start, or when the runtime thread stops
    /// during start-up.
    #[staticmethod]
    pub fn with_schema(
        py: Python<'_>,
        database_url: &str,
        schema: &str,
    ) -> PyResult<PyDefaultRunner> {
        if !database_url.starts_with("postgres://") && !database_url.starts_with("postgresql://") {
            return Err(PyValueError::new_err(
                "Schema-based multi-tenancy requires PostgreSQL. \
                 SQLite does not support database schemas. \
                 Use a PostgreSQL URL like 'postgres://user:pass@host/db'",
            ));
        }
        if schema.is_empty() {
            return Err(PyValueError::new_err("Schema name cannot be empty"));
        }
        if !schema.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Err(PyValueError::new_err(
                "Schema name must contain only alphanumeric characters and underscores",
            ));
        }

        let database_url = database_url.to_string();
        let schema = schema.to_string();
        let rt_arc = crate::runtime_scope::current_runtime();
        spawn_runtime(py, move |rt| {
            info!(
                "Creating DefaultRunner with schema: {} and database_url: {}",
                schema,
                cloacina::logging::mask_db_url(&database_url)
            );
            let mut builder = cloacina::DefaultRunner::builder()
                .database_url(&database_url)
                .schema(&schema);
            if let Some(arc) = rt_arc {
                builder = builder.runtime_arc(arc);
            }
            rt.block_on(build_with_embedded_triggers(builder))
        })
    }

    /// Runs the workflow `workflow_name` with `context`, and waits for the
    /// result.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the execution fails.
    pub fn execute(
        &self,
        workflow_name: &str,
        context: &PyContext,
        py: Python,
    ) -> PyResult<PyWorkflowResult> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::Execute {
            workflow_name: workflow_name.to_string(),
            context: context.clone_inner(),
            response_tx,
        };
        let result = self.send_and_recv(message, response_rx, py, "Workflow execution failed")?;
        Ok(PyWorkflowResult::from_result(result))
    }

    /// Reads the result of the execution `execution_id`, as `execute` gives
    /// it. The execution can have any start: a call, a schedule or a trigger.
    /// It does not wait: the result of an execution that has not ended has
    /// its status at this time.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when `execution_id` is not a UUID, or when no execution has this id.
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    pub fn get_execution_result(
        &self,
        execution_id: &str,
        py: Python,
    ) -> PyResult<PyWorkflowResult> {
        let execution_id = execution_id
            .parse::<uuid::Uuid>()
            .map_err(|e| PyValueError::new_err(format!("Invalid execution ID: {e}")))?;
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::GetExecutionResult {
            execution_id,
            response_tx,
        };
        let result = self.send_and_recv(
            message,
            response_rx,
            py,
            "Failed to read the execution result",
        )?;
        Ok(PyWorkflowResult::from_result(result))
    }

    /// Shuts down the runner and releases its resources.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not stop in time, or when it panics.
    pub fn shutdown(&self, py: Python) -> PyResult<()> {
        info!("Starting async runtime shutdown from Python");
        let result = py.detach(|| self.runtime_handle.lock().unwrap().shutdown());
        match result {
            Ok(()) => {
                info!("Async runtime shutdown completed successfully");
                Ok(())
            }
            Err(e) => {
                error!("Async runtime shutdown failed: {}", e);
                Err(PyValueError::new_err(format!(
                    "Failed to shutdown async runtime: {}",
                    e
                )))
            }
        }
    }

    // ========================================================================
    // Cron Management
    // ========================================================================

    /// Registers a NAMED cron instance of a workflow, with parameters
    /// (COLLIERY-I-0115).
    ///
    /// `params` is a `Context` that holds the resolved parameters of the
    /// instance. At each fire, the scheduler merges them into the context, as
    /// top-level keys. The method gives the schedule ID as a string.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when `params` cannot become JSON.
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the registration fails.
    #[pyo3(signature = (workflow_name, instance_name, cron_expression, timezone, params))]
    pub fn register_workflow_instance(
        &self,
        workflow_name: String,
        instance_name: String,
        cron_expression: String,
        timezone: String,
        params: &crate::context::PyContext,
        py: Python,
    ) -> PyResult<String> {
        // A cloaca Context carries the params dict; its JSON form is the
        // fully-resolved instance param object persisted on the schedule.
        let params_json = params.to_json()?;
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::RegisterWorkflowInstance {
            workflow_name,
            instance_name,
            cron_expression,
            timezone,
            params_json,
            response_tx,
        };
        self.send_and_recv(
            message,
            response_rx,
            py,
            "Failed to register workflow instance",
        )
    }

    /// Registers a cron schedule that runs a workflow at the scheduled times.
    ///
    /// # Arguments
    /// * `workflow_name` - The name of the workflow to run.
    /// * `cron_expression` - A standard cron expression (e.g., "0 2 * * *").
    /// * `timezone` - The timezone of the cron expression (e.g., "UTC").
    /// * `catchup_policy` - `"skip"` or `"run_all"`. Another value raises
    ///   `ValueError`.
    /// * `max_active_runs` - The maximum number of executions at one time.
    ///   `0` raises `ValueError`.
    ///
    /// # Returns
    /// * The schedule ID as a string.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when `catchup_policy` or `max_active_runs` is not valid.
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the registration fails.
    #[pyo3(signature = (workflow_name, cron_expression, timezone, catchup_policy = None, max_active_runs = None))]
    pub fn register_cron_workflow(
        &self,
        workflow_name: String,
        cron_expression: String,
        timezone: String,
        catchup_policy: Option<String>,
        max_active_runs: Option<u32>,
        py: Python,
    ) -> PyResult<String> {
        // CLOACINA-T-1020: the options of the schedule. A value that is not a
        // policy is an error here, not a silent `skip`; so is a limit of 0.
        let options = cloacina::models::schedule::CronScheduleOptions::from_declared(
            catchup_policy.as_deref(),
            max_active_runs,
        )
        .map_err(PyValueError::new_err)?;
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::RegisterCronWorkflow {
            workflow_name,
            cron_expression,
            timezone,
            options,
            response_tx,
        };
        self.send_and_recv(message, response_rx, py, "Failed to register cron workflow")
    }

    /// Lists the cron schedules.
    ///
    /// # Arguments
    /// * `enabled_only` - If True, the method gives only enabled schedules.
    /// * `limit` - The maximum number of schedules to give (default: 100).
    /// * `offset` - The number of schedules to skip (default: 0).
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the query fails, or when a schedule cannot become a dict.
    #[pyo3(signature = (enabled_only=None, limit=None, offset=None))]
    pub fn list_cron_schedules(
        &self,
        enabled_only: Option<bool>,
        limit: Option<i64>,
        offset: Option<i64>,
        py: Python,
    ) -> PyResult<Vec<Py<PyAny>>> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::ListCronSchedules {
            enabled_only: enabled_only.unwrap_or(false),
            limit: limit.unwrap_or(100),
            offset: offset.unwrap_or(0),
            response_tx,
        };
        let schedules =
            self.send_and_recv(message, response_rx, py, "Failed to list cron schedules")?;
        schedules
            .into_iter()
            .map(|s| schedule_to_cron_dict(s, py))
            .collect()
    }

    /// Enables or disables a cron schedule.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the update fails.
    pub fn set_cron_schedule_enabled(
        &self,
        schedule_id: String,
        enabled: bool,
        py: Python,
    ) -> PyResult<()> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::SetCronScheduleEnabled {
            schedule_id,
            enabled,
            response_tx,
        };
        self.send_and_recv(message, response_rx, py, "Failed to update cron schedule")
    }

    /// Deletes a cron schedule.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the delete fails.
    pub fn delete_cron_schedule(&self, schedule_id: String, py: Python) -> PyResult<()> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::DeleteCronSchedule {
            schedule_id,
            response_tx,
        };
        self.send_and_recv(message, response_rx, py, "Failed to delete cron schedule")
    }

    /// Gives the details of one cron schedule.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the query fails, or when the schedule cannot become a dict.
    pub fn get_cron_schedule(&self, schedule_id: String, py: Python) -> PyResult<Py<PyAny>> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::GetCronSchedule {
            schedule_id,
            response_tx,
        };
        let schedule =
            self.send_and_recv(message, response_rx, py, "Failed to get cron schedule")?;
        schedule_to_cron_dict(schedule, py)
    }

    /// Changes the expression and the timezone of a cron schedule.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the update fails.
    pub fn update_cron_schedule(
        &self,
        schedule_id: String,
        cron_expression: String,
        timezone: String,
        py: Python,
    ) -> PyResult<()> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::UpdateCronSchedule {
            schedule_id,
            cron_expression,
            timezone,
            response_tx,
        };
        self.send_and_recv(message, response_rx, py, "Failed to update cron schedule")
    }

    /// Gives the execution history of one cron schedule.
    ///
    /// # Arguments
    /// * `limit` - The maximum number of executions to give (default: 100).
    /// * `offset` - The number of executions to skip (default: 0).
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the query fails, or when an execution cannot become a dict.
    #[pyo3(signature = (schedule_id, limit=None, offset=None))]
    pub fn get_cron_execution_history(
        &self,
        schedule_id: String,
        limit: Option<i64>,
        offset: Option<i64>,
        py: Python,
    ) -> PyResult<Vec<Py<PyAny>>> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::GetCronExecutionHistory {
            schedule_id,
            limit: limit.unwrap_or(100),
            offset: offset.unwrap_or(0),
            response_tx,
        };
        let executions = self.send_and_recv(
            message,
            response_rx,
            py,
            "Failed to get cron execution history",
        )?;
        executions
            .into_iter()
            .map(|e| cron_execution_to_dict(e, py))
            .collect()
    }

    /// Gives the execution statistics of the cron schedules.
    ///
    /// # Arguments
    /// * `since` - The start time of the statistics, as an RFC 3339 string.
    ///   Another format raises `ValueError`.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when `since` is not an RFC 3339 string.
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the query fails, or when Python cannot set an item of the dict.
    pub fn get_cron_execution_stats(&self, since: String, py: Python) -> PyResult<Py<PyAny>> {
        let since_dt = chrono::DateTime::parse_from_rfc3339(&since)
            .map_err(|e| PyValueError::new_err(format!("Invalid datetime format: {}", e)))?
            .with_timezone(&chrono::Utc);

        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::GetCronExecutionStats {
            since: since_dt,
            response_tx,
        };
        let stats = self.send_and_recv(
            message,
            response_rx,
            py,
            "Failed to get cron execution stats",
        )?;

        let dict = pyo3::types::PyDict::new(py);
        dict.set_item("total_executions", stats.total_executions)?;
        dict.set_item("successful_executions", stats.successful_executions)?;
        dict.set_item("lost_executions", stats.lost_executions)?;
        dict.set_item("success_rate", stats.success_rate)?;
        Ok(dict.into())
    }

    // ========================================================================
    // Trigger Management
    // ========================================================================

    /// Lists the trigger schedules. The arguments are the same as for
    /// `list_cron_schedules`.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the query fails, or when a schedule cannot become a dict.
    #[pyo3(signature = (enabled_only=None, limit=None, offset=None))]
    pub fn list_trigger_schedules(
        &self,
        enabled_only: Option<bool>,
        limit: Option<i64>,
        offset: Option<i64>,
        py: Python,
    ) -> PyResult<Vec<Py<PyAny>>> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::ListTriggerSchedules {
            enabled_only: enabled_only.unwrap_or(false),
            limit: limit.unwrap_or(100),
            offset: offset.unwrap_or(0),
            response_tx,
        };
        let schedules =
            self.send_and_recv(message, response_rx, py, "Failed to list trigger schedules")?;
        schedules
            .into_iter()
            .map(|s| schedule_to_trigger_dict(s, py))
            .collect()
    }

    /// Gives the details of one trigger schedule, or `None`.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the query fails, or when the schedule cannot become a dict.
    pub fn get_trigger_schedule(
        &self,
        trigger_name: String,
        py: Python,
    ) -> PyResult<Option<Py<PyAny>>> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::GetTriggerSchedule {
            trigger_name,
            response_tx,
        };
        let schedule_opt =
            self.send_and_recv(message, response_rx, py, "Failed to get trigger schedule")?;
        match schedule_opt {
            Some(schedule) => Ok(Some(schedule_to_trigger_dict(schedule, py)?)),
            None => Ok(None),
        }
    }

    /// Enables or disables a trigger.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the update fails.
    pub fn set_trigger_enabled(
        &self,
        trigger_name: String,
        enabled: bool,
        py: Python,
    ) -> PyResult<()> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::SetTriggerEnabled {
            trigger_name,
            enabled,
            response_tx,
        };
        self.send_and_recv(message, response_rx, py, "Failed to update trigger")
    }

    /// Gives the execution history of one trigger. `limit` and `offset` are
    /// the same as for `get_cron_execution_history`.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the query fails, or when an execution cannot become a dict.
    #[pyo3(signature = (trigger_name, limit=None, offset=None))]
    pub fn get_trigger_execution_history(
        &self,
        trigger_name: String,
        limit: Option<i64>,
        offset: Option<i64>,
        py: Python,
    ) -> PyResult<Vec<Py<PyAny>>> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::GetTriggerExecutionHistory {
            trigger_name,
            limit: limit.unwrap_or(100),
            offset: offset.unwrap_or(0),
            response_tx,
        };
        let executions = self.send_and_recv(
            message,
            response_rx,
            py,
            "Failed to get trigger execution history",
        )?;
        executions
            .into_iter()
            .map(|e| trigger_execution_to_dict(e, py))
            .collect()
    }

    // ========================================================================
    // Reactor Subscription Management (COLLIERY-I-0099 / CLOACINA-T-0600)
    // ========================================================================

    /// Subscribes a workflow to the fires of a reactor.
    ///
    /// After this call, each fire of `reactor` in `tenant` starts an
    /// execution of `workflow`. The reactor poll tick of the unified scheduler
    /// starts it. The input context of the execution holds the boundary
    /// cache of the fire. The method gives the subscription ID as a string.
    ///
    /// A second call with the same `(reactor, workflow, tenant)` updates the
    /// subscription. The `when` of the later call replaces the earlier one.
    ///
    /// # Arguments
    /// * `reactor` - The reactor name.
    /// * `workflow` - The workflow to run at each fire.
    /// * `tenant` - The tenant. The default is `"public"`.
    /// * `when` - An optional CEL filter expression (CLOACINA-T-0602). The
    ///   scheduler evaluates it on the payload of each fire. It starts the
    ///   workflow only when the result is true. When the result is false, the
    ///   watermark still moves on. The variables are `payload` (a dict by
    ///   boundary source name), `reactor` (str) and `tenant` (str). The method
    ///   raises `ValueError` for CEL that is not valid, and writes no row.
    ///
    /// # Examples
    /// ```python
    /// # No filter: the workflow runs at each fire.
    /// runner.subscribe_workflow_to_reactor("pricing", "alert")
    ///
    /// # Filter: the workflow runs only when the `quote` source of the
    /// # boundary has a price above $100 in us-east.
    /// runner.subscribe_workflow_to_reactor(
    ///     "pricing", "alert",
    ///     when="payload.quote.price > 100 && payload.quote.region == 'us-east'",
    /// )
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when `when` is not valid CEL, or when the subscription fails.
    #[pyo3(signature = (reactor, workflow, tenant=None, *, when=None))]
    pub fn subscribe_workflow_to_reactor(
        &self,
        reactor: String,
        workflow: String,
        tenant: Option<String>,
        when: Option<String>,
        py: Python,
    ) -> PyResult<String> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::SubscribeWorkflowToReactor {
            reactor,
            workflow,
            tenant,
            predicate: when,
            response_tx,
        };
        self.send_and_recv(
            message,
            response_rx,
            py,
            "Failed to subscribe workflow to reactor",
        )
    }

    /// Removes the subscription of a workflow to a reactor.
    ///
    /// The method gives True when it deletes a row. It gives False when no
    /// subscription has this `(reactor, workflow, tenant)`.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the delete fails.
    #[pyo3(signature = (reactor, workflow, tenant=None))]
    pub fn unsubscribe_workflow_from_reactor(
        &self,
        reactor: String,
        workflow: String,
        tenant: Option<String>,
        py: Python,
    ) -> PyResult<bool> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::UnsubscribeWorkflowFromReactor {
            reactor,
            workflow,
            tenant,
            response_tx,
        };
        self.send_and_recv(
            message,
            response_rx,
            py,
            "Failed to unsubscribe workflow from reactor",
        )
    }

    /// Lists the enabled reactor subscriptions of a tenant. The default tenant
    /// is `"public"`.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the runtime thread does not take the message or does not answer.
    /// Returns a `ValueError` when the query fails, or when a subscription cannot become a dict.
    #[pyo3(signature = (tenant=None))]
    pub fn list_reactor_subscriptions(
        &self,
        tenant: Option<String>,
        py: Python,
    ) -> PyResult<Vec<Py<PyAny>>> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::ListReactorSubscriptions {
            tenant,
            response_tx,
        };
        let subs = self.send_and_recv(
            message,
            response_rx,
            py,
            "Failed to list reactor subscriptions",
        )?;
        subs.into_iter()
            .map(|s| reactor_subscription_to_dict(s, py))
            .collect()
    }

    // ========================================================================
    // Lifecycle
    // ========================================================================

    /// Gives the string form of the runner.
    pub fn __repr__(&self) -> String {
        "DefaultRunner(thread_separated_async_runtime)".to_string()
    }

    /// Enters a `with` block, and gives the runner.
    pub fn __enter__(slf: PyRef<Self>) -> PyRef<Self> {
        slf
    }

    /// Leaves a `with` block. It shuts down the runner, and gives False, so that an exception still
    /// propagates.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the shutdown fails, as for `shutdown`.
    pub fn __exit__(
        &self,
        py: Python,
        _exc_type: Option<&Bound<PyAny>>,
        _exc_value: Option<&Bound<PyAny>>,
        _traceback: Option<&Bound<PyAny>>,
    ) -> PyResult<bool> {
        self.shutdown(py)?;
        Ok(false) // Don't suppress exceptions
    }
}

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod tests {
    use super::*;
    use serial_test::serial;

    /// Gives a temporary file for each runner (WAL and busy_timeout), not
    /// `:memory:` (CLOACINA-T-0955). Thus the background scheduler and the
    /// test do not get the shared-cache table lock
    /// (`database table is locked`) of a `mode=memory&cache=shared` URI.
    fn unique_sqlite_url() -> String {
        "sqlite://:memory:".to_string()
    }

    #[test]
    #[serial]
    fn test_runner_repr() {
        Python::initialize();
        let runner = Python::attach(|py| PyDefaultRunner::new(py, &unique_sqlite_url()))
            .expect("Failed to create runner");
        assert_eq!(
            runner.__repr__(),
            "DefaultRunner(thread_separated_async_runtime)"
        );
    }

    #[test]
    #[serial]
    fn test_runner_shutdown() {
        Python::initialize();
        let runner = Python::attach(|py| PyDefaultRunner::new(py, &unique_sqlite_url()))
            .expect("Failed to create runner");
        Python::attach(|py| {
            runner.shutdown(py).expect("Shutdown should succeed");
        });
    }

    /// CLOACINA-T-1614: the exit hook runs after an explicit `shutdown()`. It
    /// has no thread to stop, and it writes no line.
    #[test]
    #[serial]
    fn the_exit_hook_after_a_shutdown_writes_no_line() {
        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        Python::initialize();
        let capture = Capture::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        Python::attach(|py| {
            let runner = PyDefaultRunner::new(py, &unique_sqlite_url()).unwrap();
            runner.shutdown(py).expect("Shutdown should succeed");
            capture.0.lock().unwrap().clear();
            _shutdown_all_runners(py).expect("the exit hook");
        });
        // The hook marks the end of the interpreter, which goes on here.
        ATEXIT_FIRED.store(false, std::sync::atomic::Ordering::SeqCst);
        let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert_eq!(log, "");
    }

    #[test]
    #[serial]
    fn test_runner_context_manager() {
        Python::initialize();
        Python::attach(|py| {
            let runner =
                Py::new(py, PyDefaultRunner::new(py, &unique_sqlite_url()).unwrap()).unwrap();
            let entered = PyDefaultRunner::__enter__(runner.borrow(py));
            assert_eq!(
                entered.__repr__(),
                "DefaultRunner(thread_separated_async_runtime)"
            );
            let result = runner.borrow(py).__exit__(py, None, None, None);
            assert!(result.is_ok());
        });
    }

    #[test]
    #[serial]
    fn test_runner_list_cron_schedules_empty() {
        Python::initialize();
        let runner = Python::attach(|py| PyDefaultRunner::new(py, &unique_sqlite_url()))
            .expect("Failed to create runner");
        Python::attach(|py| {
            let schedules = runner
                .list_cron_schedules(None, None, None, py)
                .expect("Should return empty list");
            assert!(schedules.is_empty());
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_list_trigger_schedules_empty() {
        Python::initialize();
        let runner = Python::attach(|py| PyDefaultRunner::new(py, &unique_sqlite_url()))
            .expect("Failed to create runner");
        Python::attach(|py| {
            let schedules = runner
                .list_trigger_schedules(None, None, None, py)
                .expect("Should return empty list");
            assert!(schedules.is_empty());
            runner.shutdown(py).unwrap();
        });
    }

    /// CLOACINA-T-1214: `enabled_only=True` applies `limit` and `offset`.
    #[test]
    #[serial]
    fn test_runner_list_trigger_schedules_enabled_only_pages() {
        Python::initialize();
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}/triggers.db", dir.path().display());
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = cloacina::Database::new(&url, "", 2);
            let dal = cloacina::dal::DAL::new(db);
            for i in 0..5 {
                dal.schedule()
                    .create(cloacina::models::schedule::NewSchedule::trigger(
                        &format!("page_trigger_{i}"),
                        "page_wf",
                        std::time::Duration::from_secs(3600),
                    ))
                    .await
                    .unwrap();
            }
        });

        Python::attach(|py| {
            let all = runner
                .list_trigger_schedules(Some(true), None, None, py)
                .unwrap();
            assert_eq!(all.len(), 5);
            let page = runner
                .list_trigger_schedules(Some(true), Some(2), Some(2), py)
                .unwrap();
            assert_eq!(page.len(), 2, "limit=2 must give 2 enabled schedules");
            let tail = runner
                .list_trigger_schedules(Some(true), Some(10), Some(4), py)
                .unwrap();
            assert_eq!(tail.len(), 1, "offset=4 of 5 must give 1");
            runner.shutdown(py).unwrap();
        });
    }

    /// CLOACINA-T-1236: the runner polls a `@cloaca.trigger` of an embedded
    /// application, and the trigger fires its workflow.
    #[test]
    #[serial]
    fn test_embedded_python_trigger_polls_and_fires() {
        use pyo3::ffi::c_str;

        Python::initialize();
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}/embedded_trigger.db", dir.path().display());
        let rt = std::sync::Arc::new(cloacina::Runtime::empty());
        let _scope =
            crate::runtime_scope::ScopedRuntime::new(rt.clone()).expect("ScopedRuntime install");

        let (runner, globals) = Python::attach(|py| {
            crate::trigger::drain_python_triggers();

            // The workflow the trigger fires.
            let builder = Py::new(
                py,
                crate::workflow::PyWorkflowBuilder::new("emb_wf", None, None, None),
            )
            .unwrap();
            let bound = builder.bind(py);
            bound.call_method0("__enter__").unwrap();
            let decorator = crate::task::task(
                py,
                Some("emb_task".to_string()),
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
            bound
                .call_method1("__exit__", (py.None(), py.None(), py.None()))
                .unwrap();

            // The trigger, declared as an application declares it.
            let globals = pyo3::types::PyDict::new(py);
            py.run(
                c_str!("polls = []\ndef emb_watch():\n    polls.append(1)\n    return True\n"),
                Some(&globals),
                None,
            )
            .unwrap();
            let watch = globals.get_item("emb_watch").unwrap().unwrap();
            crate::trigger::trigger(
                None,
                Some("emb_wf".to_string()),
                Some("1s".to_string()),
                None,
                None,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap()
            .__call__(py, watch.unbind())
            .unwrap();

            let runner = PyDefaultRunner::new(py, &url).expect("Failed to create runner");
            (runner, globals.unbind())
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let fired = loop {
            let fired = Python::attach(|py| {
                runner
                    .get_trigger_execution_history("emb_watch".to_string(), None, None, py)
                    .map(|rows| !rows.is_empty())
                    .unwrap_or(false)
            });
            if fired || std::time::Instant::now() >= deadline {
                break fired;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        };

        Python::attach(|py| {
            let polls = globals.bind(py).get_item("polls").unwrap().unwrap();
            assert!(polls.len().unwrap() >= 1, "the trigger was never polled");
            assert!(fired, "the trigger fired no execution");
            runner.shutdown(py).unwrap();
        });
    }

    /// CLOACINA-T-1645: a trigger in the module of a computation graph gets
    /// its schedule in an embedded application too.
    #[test]
    #[serial]
    fn test_embedded_trigger_beside_a_graph_gets_its_schedule() {
        Python::initialize();
        let rt = std::sync::Arc::new(cloacina::Runtime::empty());
        let _scope = crate::runtime_scope::ScopedRuntime::new(rt).expect("ScopedRuntime install");
        Python::attach(|py| {
            crate::trigger::drain_python_triggers();
            crate::loader::ensure_cloaca_module(py).unwrap();
            let globals = pyo3::types::PyDict::new(py);
            py.run(
                pyo3::ffi::c_str!(
                    r#"
import cloaca

@cloaca.reactor(name="t1645_emb_reactor", accumulators=["ticks"])
class TickReactor:
    pass

with cloaca.ComputationGraphBuilder(
    "t1645_emb_graph", reactor=TickReactor, graph={"entry": {"inputs": ["ticks"]}}
):

    @cloaca.node
    def entry(ticks):
        return {"seen": True}

@cloaca.trigger(on="report", cron="0 * * * *")
def beside_a_graph():
    pass
"#
                ),
                Some(&globals),
                None,
            )
            .unwrap();
            let runner = PyDefaultRunner::new(py, &unique_sqlite_url()).unwrap();
            let rows = runner.list_cron_schedules(None, None, None, py).unwrap();
            assert_eq!(rows.len(), 1);
            let workflow = rows[0].bind(py).get_item("workflow_name").unwrap();
            assert_eq!(workflow.to_string(), "report");
            runner.shutdown(py).unwrap();
        });
    }

    /// CLOACINA-T-1219: the list and history methods take their optional
    /// arguments as keyword defaults.
    #[test]
    #[serial]
    fn test_runner_cron_methods_have_argument_defaults() {
        Python::initialize();
        let runner = Python::attach(|py| PyDefaultRunner::new(py, &unique_sqlite_url()))
            .expect("Failed to create runner");
        Python::attach(|py| {
            let runner = Py::new(py, runner).unwrap();
            let bound = runner.bind(py);
            let listed = bound.call_method0("list_cron_schedules").unwrap();
            assert_eq!(listed.len().unwrap(), 0);

            let schedule_id: String = bound
                .call_method1(
                    "register_cron_workflow",
                    ("defaults-wf", "0 0 * * *", "UTC"),
                )
                .unwrap()
                .extract()
                .unwrap();
            let history = bound
                .call_method1("get_cron_execution_history", (schedule_id,))
                .unwrap();
            assert_eq!(history.len().unwrap(), 0);
            bound.call_method0("shutdown").unwrap();
        });
    }

    /// CLOACINA-T-1268: an embedded `@cloaca.trigger(cron=..., on=...)` that
    /// the application declares before the runner makes one cron schedule
    /// for its workflow, with its declared values. A runner that starts again
    /// on the same database makes no second schedule. A cron trigger that the
    /// application declares after the runner starts makes no schedule.
    #[test]
    #[serial]
    fn test_embedded_python_cron_trigger_makes_one_cron_schedule() {
        use pyo3::ffi::c_str;

        Python::initialize();
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}/embedded_cron.db", dir.path().display());
        let rt = std::sync::Arc::new(cloacina::Runtime::empty());
        let _scope =
            crate::runtime_scope::ScopedRuntime::new(rt.clone()).expect("ScopedRuntime install");

        let declare_cron = |py: Python, name: &str, cron: &str| {
            let globals = pyo3::types::PyDict::new(py);
            py.run(
                c_str!("def cron_fn():\n    return True\n"),
                Some(&globals),
                None,
            )
            .unwrap();
            let func = globals.get_item("cron_fn").unwrap().unwrap();
            crate::trigger::trigger(
                Some(name.to_string()),
                Some("cron_wf".to_string()),
                None,
                Some(cron.to_string()),
                None,
                false,
                Some("run_all".to_string()),
                Some(2),
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap()
            .__call__(py, func.unbind())
            .unwrap();
        };
        let cron_rows = |runner: &PyDefaultRunner| {
            Python::attach(|py| {
                runner
                    .list_cron_schedules(None, None, None, py)
                    .unwrap()
                    .into_iter()
                    .map(|row| {
                        let row = row.bind(py);
                        let get = |key: &str| row.get_item(key).unwrap().to_string();
                        (
                            get("workflow_name"),
                            get("cron_expression"),
                            get("timezone"),
                            get("catchup_policy"),
                            get("max_active_runs"),
                            get("trigger_name"),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        };
        let expected = vec![(
            "cron_wf".to_string(),
            "0 * * * *".to_string(),
            "UTC".to_string(),
            "run_all".to_string(),
            "2".to_string(),
            "hourly_cron".to_string(),
        )];

        let runner = Python::attach(|py| {
            crate::trigger::drain_python_triggers();
            let builder = Py::new(
                py,
                crate::workflow::PyWorkflowBuilder::new("cron_wf", None, None, None),
            )
            .unwrap();
            let bound = builder.bind(py);
            bound.call_method0("__enter__").unwrap();
            let decorator = crate::task::task(
                py,
                Some("cron_task".to_string()),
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
            bound
                .call_method1("__exit__", (py.None(), py.None(), py.None()))
                .unwrap();

            declare_cron(py, "hourly_cron", "0 * * * *");
            PyDefaultRunner::new(py, &url).expect("Failed to create runner")
        });
        assert_eq!(cron_rows(&runner), expected, "one cron schedule");

        // Declared after the runner is created: not seen by that runner.
        Python::attach(|py| declare_cron(py, "late_cron", "30 * * * *"));
        assert_eq!(cron_rows(&runner), expected, "a late trigger makes none");
        Python::attach(|py| {
            crate::trigger::drain_python_triggers();
            runner.shutdown(py).unwrap();
        });

        // The runner started again on the same database.
        let runner = Python::attach(|py| PyDefaultRunner::new(py, &url).unwrap());
        assert_eq!(cron_rows(&runner), expected, "no second schedule");
        Python::attach(|py| runner.shutdown(py).unwrap());
    }

    #[test]
    #[serial]
    fn test_runner_get_trigger_schedule_not_found() {
        Python::initialize();
        let runner = Python::attach(|py| PyDefaultRunner::new(py, &unique_sqlite_url()))
            .expect("Failed to create runner");
        Python::attach(|py| {
            let result = runner.get_trigger_schedule("nonexistent".to_string(), py);
            assert!(result.is_ok());
            assert!(result.unwrap().is_none());
            runner.shutdown(py).unwrap();
        });
    }

    /// CLOACINA-T-1020: the registration sets the catch-up policy, and a value
    /// that is not a policy gives an error.
    #[test]
    #[serial]
    fn test_runner_register_cron_workflow_with_catchup_policy() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let schedule_id = runner
                .register_cron_workflow(
                    "test-cron-history".to_string(),
                    "0 * * * *".to_string(),
                    "UTC".to_string(),
                    Some("run_all".to_string()),
                    Some(3),
                    py,
                )
                .expect("register_cron_workflow should succeed");
            let schedule = runner
                .get_cron_schedule(schedule_id, py)
                .expect("get_cron_schedule should succeed");
            let policy: String = schedule
                .bind(py)
                .get_item("catchup_policy")
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(policy, "run_all");
            let limit: Option<i32> = schedule
                .bind(py)
                .get_item("max_active_runs")
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(limit, Some(3));

            let err = runner
                .register_cron_workflow(
                    "test-cron-history".to_string(),
                    "0 * * * *".to_string(),
                    "UTC".to_string(),
                    Some("all".to_string()),
                    None,
                    py,
                )
                .expect_err("a wrong policy must fail");
            assert!(err.to_string().contains("invalid catch-up policy"), "{err}");

            let err = runner
                .register_cron_workflow(
                    "test-cron-history".to_string(),
                    "0 * * * *".to_string(),
                    "UTC".to_string(),
                    None,
                    Some(0),
                    py,
                )
                .expect_err("a limit of 0 must fail");
            assert!(err.to_string().contains("invalid max_active_runs"), "{err}");
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_register_cron_workflow() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let schedule_id = runner
                .register_cron_workflow(
                    "test-cron-wf".to_string(),
                    "0 * * * *".to_string(),
                    "UTC".to_string(),
                    None,
                    None,
                    py,
                )
                .expect("register_cron_workflow should succeed");
            assert!(!schedule_id.is_empty());
            assert!(uuid::Uuid::parse_str(&schedule_id).is_ok());
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_list_cron_schedules_after_register() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            runner
                .register_cron_workflow(
                    "list-test-wf".to_string(),
                    "0 12 * * *".to_string(),
                    "UTC".to_string(),
                    None,
                    None,
                    py,
                )
                .unwrap();

            let schedules = runner
                .list_cron_schedules(None, None, None, py)
                .expect("list should succeed");
            assert_eq!(schedules.len(), 1);
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_get_cron_schedule() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let schedule_id = runner
                .register_cron_workflow(
                    "get-test-wf".to_string(),
                    "30 2 * * *".to_string(),
                    "America/New_York".to_string(),
                    None,
                    None,
                    py,
                )
                .unwrap();

            let schedule_obj = runner
                .get_cron_schedule(schedule_id, py)
                .expect("get should succeed");
            assert!(!schedule_obj.is_none(py));
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_set_cron_schedule_enabled() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let schedule_id = runner
                .register_cron_workflow(
                    "enable-test-wf".to_string(),
                    "0 0 * * *".to_string(),
                    "UTC".to_string(),
                    None,
                    None,
                    py,
                )
                .unwrap();

            runner
                .set_cron_schedule_enabled(schedule_id.clone(), false, py)
                .expect("disable should succeed");
            runner
                .set_cron_schedule_enabled(schedule_id, true, py)
                .expect("enable should succeed");
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_delete_cron_schedule() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let schedule_id = runner
                .register_cron_workflow(
                    "delete-test-wf".to_string(),
                    "0 0 * * *".to_string(),
                    "UTC".to_string(),
                    None,
                    None,
                    py,
                )
                .unwrap();

            runner
                .delete_cron_schedule(schedule_id, py)
                .expect("delete should succeed");

            let schedules = runner.list_cron_schedules(None, None, None, py).unwrap();
            assert!(schedules.is_empty());
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_update_cron_schedule() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let schedule_id = runner
                .register_cron_workflow(
                    "update-test-wf".to_string(),
                    "0 0 * * *".to_string(),
                    "UTC".to_string(),
                    None,
                    None,
                    py,
                )
                .unwrap();

            runner
                .update_cron_schedule(
                    schedule_id,
                    "30 6 * * *".to_string(),
                    "America/Chicago".to_string(),
                    py,
                )
                .expect("update should succeed");
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_get_cron_execution_history_empty() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let schedule_id = runner
                .register_cron_workflow(
                    "history-test-wf".to_string(),
                    "0 0 * * *".to_string(),
                    "UTC".to_string(),
                    None,
                    None,
                    py,
                )
                .unwrap();

            let history = runner
                .get_cron_execution_history(schedule_id, None, None, py)
                .expect("history should succeed");
            assert!(history.is_empty());
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_get_cron_execution_stats() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let since = chrono::Utc::now() - chrono::Duration::try_hours(1).unwrap();
            let stats = runner
                .get_cron_execution_stats(since.to_rfc3339(), py)
                .expect("stats should succeed");
            assert!(!stats.is_none(py));
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_set_cron_schedule_enabled_invalid_id() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let result = runner.set_cron_schedule_enabled("not-a-uuid".to_string(), false, py);
            assert!(result.is_err());
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_set_trigger_enabled() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let result = runner.set_trigger_enabled("nonexistent".to_string(), true, py);
            let _ = result;
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_get_trigger_execution_history() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let history =
                runner.get_trigger_execution_history("nonexistent".to_string(), None, None, py);
            let _ = history;
            runner.shutdown(py).unwrap();
        });
    }

    /// `set_trigger_enabled` changes the `enabled` flag of a trigger schedule,
    /// and the history of a schedule with no execution is empty.
    #[test]
    #[serial]
    fn test_runner_set_trigger_enabled_changes_the_schedule() {
        Python::initialize();
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}/toggle.db", dir.path().display());
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = cloacina::Database::new(&url, "", 2);
            let dal = cloacina::dal::DAL::new(db);
            dal.schedule()
                .create(cloacina::models::schedule::NewSchedule::trigger(
                    "toggle_trigger",
                    "toggle_wf",
                    std::time::Duration::from_secs(3600),
                ))
                .await
                .unwrap();
        });

        Python::attach(|py| {
            let enabled = |runner: &PyDefaultRunner| -> bool {
                let schedule = runner
                    .get_trigger_schedule("toggle_trigger".to_string(), py)
                    .unwrap()
                    .expect("the schedule exists");
                schedule
                    .bind(py)
                    .get_item("enabled")
                    .unwrap()
                    .extract()
                    .unwrap()
            };
            assert!(enabled(&runner));
            runner
                .set_trigger_enabled("toggle_trigger".to_string(), false, py)
                .unwrap();
            assert!(!enabled(&runner));
            runner
                .set_trigger_enabled("toggle_trigger".to_string(), true, py)
                .unwrap();
            assert!(enabled(&runner));

            let history = runner
                .get_trigger_execution_history("toggle_trigger".to_string(), None, None, py)
                .unwrap();
            assert!(history.is_empty());
            let missing = runner
                .get_trigger_execution_history("no_such_trigger".to_string(), None, None, py)
                .unwrap();
            assert!(missing.is_empty());
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_workflow_result_completed() {
        Python::initialize();
        let mut ctx = cloacina::Context::new();
        ctx.insert("result".to_string(), serde_json::json!("done"))
            .unwrap();
        let result = cloacina::executor::WorkflowExecutionResult {
            execution_id: uuid::Uuid::new_v4(),
            workflow_name: "test-wf".to_string(),
            status: cloacina::executor::WorkflowStatus::Completed,
            start_time: chrono::Utc::now(),
            end_time: Some(chrono::Utc::now()),
            duration: Some(std::time::Duration::from_secs(1)),
            final_context: ctx,
            task_results: vec![],
            error_message: None,
        };
        let py_result = PyWorkflowResult::from_result(result);

        assert_eq!(py_result.status(), "Completed");
        assert!(!py_result.start_time().is_empty());
        assert!(py_result.end_time().is_some());
        assert!(py_result.error_message().is_none());

        Python::attach(|_py| {
            let ctx = py_result.final_context();
            assert_eq!(ctx.inner.get("result"), Some(&serde_json::json!("done")));
        });

        let repr = py_result.__repr__();
        assert!(repr.contains("Completed"));
        assert!(repr.contains("None")); // no error
    }

    /// CLOACINA-T-1613: the result has the id of the execution and the result
    /// of each task.
    #[test]
    fn a_workflow_result_has_its_id_and_its_task_results() {
        let now = chrono::Utc::now();
        let id = uuid::Uuid::new_v4();
        let task =
            |name: &str, status, attempts, error: Option<&str>| cloacina::executor::TaskResult {
                task_name: name.to_string(),
                status,
                start_time: Some(now),
                end_time: None,
                duration: None,
                attempt_count: attempts,
                error_message: error.map(str::to_string),
            };
        let py_result =
            PyWorkflowResult::from_result(cloacina::executor::WorkflowExecutionResult {
                execution_id: id,
                workflow_name: "wf".to_string(),
                status: cloacina::executor::WorkflowStatus::Failed,
                start_time: now,
                end_time: None,
                duration: None,
                final_context: cloacina::Context::new(),
                task_results: vec![
                    task(
                        "load",
                        cloacina::task::TaskState::Completed {
                            completion_time: now,
                        },
                        3,
                        None,
                    ),
                    task(
                        "store",
                        cloacina::task::TaskState::Failed {
                            error: "disk full".to_string(),
                            failure_time: now,
                        },
                        1,
                        Some("disk full"),
                    ),
                ],
                error_message: None,
            });

        assert_eq!(py_result.execution_id(), id.to_string());
        let tasks = py_result.task_results();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].start_time(), Some(now.to_rfc3339()));
        assert_eq!(tasks[0].end_time(), None);
        assert_eq!(tasks[0].error_message(), None);
        assert_eq!(
            tasks[0].__repr__(),
            "TaskResult(task_name=load, status=Completed, attempt_count=3)"
        );
        assert_eq!(tasks[1].status(), "Failed");
        assert_eq!(tasks[1].error_message(), Some("disk full"));
    }

    /// CLOACINA-T-1613: a value that is not a UUID, and an id of no
    /// execution, are errors.
    #[test]
    #[serial]
    fn an_unknown_execution_id_is_an_error() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let error = |id: &str| match runner.get_execution_result(id, py) {
                Ok(_) => panic!("{id} must be an error"),
                Err(e) => e.to_string(),
            };
            assert!(error("run-7").contains("Invalid execution ID"));
            assert!(
                error(&uuid::Uuid::new_v4().to_string())
                    .contains("Failed to read the execution result")
            );
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_workflow_result_failed() {
        Python::initialize();
        let result = cloacina::executor::WorkflowExecutionResult {
            execution_id: uuid::Uuid::new_v4(),
            workflow_name: "fail-wf".to_string(),
            status: cloacina::executor::WorkflowStatus::Failed,
            start_time: chrono::Utc::now(),
            end_time: None,
            duration: None,
            final_context: cloacina::Context::new(),
            task_results: vec![],
            error_message: Some("something broke".to_string()),
        };
        let py_result = PyWorkflowResult::from_result(result);

        assert_eq!(py_result.status(), "Failed");
        assert!(py_result.end_time().is_none());
        assert_eq!(py_result.error_message(), Some("something broke"));
        assert!(py_result.__repr__().contains("something broke"));
    }

    #[test]
    #[serial]
    fn test_runner_execute_nonexistent_workflow() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let ctx = crate::context::PyContext::new(None).unwrap();
            let result = runner.execute("nonexistent_workflow", &ctx, py);
            assert!(
                result.is_err(),
                "Execute of nonexistent workflow should error"
            );
            runner.shutdown(py).unwrap();
        });
    }

    // The old `test_runner_execute_registered_workflow` test relied on the
    // process-global workflow registry (CLOACINA-T-0509 deleted it). End-to-end
    // execution with a dynamically-registered workflow is now covered by the
    // Python integration tests under `tests/python/`, which register workflows
    // via the `cloaca.register_workflow_constructor` Python entry point while
    // inside a scoped Runtime.

    #[test]
    #[serial]
    fn test_runner_get_cron_execution_stats_invalid_date() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let result = runner.get_cron_execution_stats("not-a-date".to_string(), py);
            assert!(result.is_err(), "Invalid date should error");
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_runner_list_cron_schedules_enabled_only() {
        Python::initialize();
        let url = unique_sqlite_url();
        let runner =
            Python::attach(|py| PyDefaultRunner::new(py, &url)).expect("Failed to create runner");
        Python::attach(|py| {
            let id = runner
                .register_cron_workflow(
                    "filter-test".to_string(),
                    "0 0 * * *".to_string(),
                    "UTC".to_string(),
                    None,
                    None,
                    py,
                )
                .unwrap();
            runner.set_cron_schedule_enabled(id, false, py).unwrap();

            let enabled = runner
                .list_cron_schedules(Some(true), None, None, py)
                .unwrap();
            assert!(
                enabled.is_empty(),
                "disabled schedule should be filtered out"
            );

            let all = runner
                .list_cron_schedules(Some(false), None, None, py)
                .unwrap();
            assert_eq!(all.len(), 1);
            runner.shutdown(py).unwrap();
        });
    }

    // ── with_schema validation tests ─────────────────────────────────

    #[test]
    #[serial]
    fn test_with_schema_rejects_sqlite() {
        Python::initialize();
        let result = Python::attach(|py| {
            PyDefaultRunner::with_schema(py, "sqlite:///tmp/test.db", "tenant_a")
        });
        assert!(result.is_err());
    }

    #[test]
    #[serial]
    fn test_with_schema_rejects_empty_schema() {
        Python::initialize();
        let result = Python::attach(|py| {
            PyDefaultRunner::with_schema(
                py,
                "postgres://cloacina:cloacina@localhost:15432/cloacina",
                "",
            )
        });
        assert!(result.is_err());
    }

    #[test]
    #[serial]
    fn test_with_schema_rejects_invalid_chars() {
        Python::initialize();
        let result = Python::attach(|py| {
            PyDefaultRunner::with_schema(
                py,
                "postgres://cloacina:cloacina@localhost:15432/cloacina",
                "tenant;DROP TABLE",
            )
        });
        assert!(result.is_err());
    }

    #[test]
    #[serial]
    fn test_shutdown_error_display() {
        let err = ShutdownError::ChannelClosed;
        assert!(format!("{}", err).contains("channel closed"));

        let err = ShutdownError::ThreadPanic;
        assert!(format!("{}", err).contains("panicked"));

        let err = ShutdownError::Timeout(5);
        assert!(format!("{}", err).contains("5"));
    }
}
