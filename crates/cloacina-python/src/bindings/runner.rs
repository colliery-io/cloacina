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

//! `DefaultRunner` and `WorkflowResult` for Python. The runner runs
//! `cloacina::runner::DefaultRunner` on a background thread with its own
//! tokio runtime; each Python call sends it a message and waits for the
//! answer. All runtime threads are joined at interpreter exit.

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

/// Timeout for waiting on runtime thread shutdown
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Errors that can occur during async runtime shutdown
#[derive(Debug, Error)]
pub enum ShutdownError {
    /// Failed to send shutdown signal to runtime thread
    #[error("Failed to send shutdown signal: channel closed")]
    ChannelClosed,

    /// Runtime thread panicked during shutdown
    #[error("Runtime thread panicked during shutdown")]
    ThreadPanic,

    /// Shutdown timed out waiting for thread to complete
    #[error("Shutdown timed out after {} seconds", .0)]
    Timeout(u64),
}

/// Message types for communication with the async runtime thread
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
    // CLOACI-I-0100 / T-0600 — reactor subscription registration API.
    // CLOACI-T-0602 added the optional CEL `predicate` field.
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

/// Handle to the background async runtime thread
struct AsyncRuntimeHandle {
    tx: mpsc::UnboundedSender<RuntimeMessage>,
    thread_handle: Option<thread::JoinHandle<()>>,
}

/// CLOACI-I-0140 (segfault class): every live runtime is registered here so the
/// module's `atexit` hook can join ALL runtime threads BEFORE interpreter
/// finalization begins. The invariant this enforces: no runtime thread may
/// outlive the interpreter, and no `PyObject` may be dropped after finalization
/// starts — the teardown race behind the rotating CI segfaults.
static LIVE_RUNNERS: Mutex<Vec<std::sync::Weak<Mutex<AsyncRuntimeHandle>>>> =
    Mutex::new(Vec::new());

/// Set once the atexit hook has drained `LIVE_RUNNERS`. Any `Drop` that fires
/// after this point is running during interpreter exit: acquiring the GIL or
/// joining a thread that might need it is unsafe, so Drop degrades to a
/// best-effort shutdown signal without a join.
static ATEXIT_FIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Shut down every still-live runner. Registered with Python's `atexit` by the
/// wheel's `#[pymodule]` init; also callable directly (idempotent — shutdown of
/// an already-joined handle is a no-op).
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
    /// Shutdown the runtime thread and wait for it to complete
    fn shutdown(&mut self) -> Result<(), ShutdownError> {
        let start = std::time::Instant::now();
        debug!("Initiating async runtime shutdown");

        // Send shutdown signal
        if let Err(e) = self.tx.send(RuntimeMessage::Shutdown) {
            error!("Failed to send shutdown signal to runtime thread: {:?}", e);
        }

        // Wait for thread to finish with timeout
        match self.thread_handle.take() {
            Some(handle) => {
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
            _ => {
                debug!("Async runtime already shut down");
                Ok(())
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
        // CLOACI-I-0140 (segfault class): after the atexit hook has fired the
        // interpreter is exiting — acquiring the GIL or joining a thread that
        // may need it is unsafe. Degrade to a best-effort shutdown signal and
        // deliberately leak the join; the process is dying anyway and a leaked
        // thread is strictly safer than a decref into a finalizing interpreter.
        if ATEXIT_FIRED.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = self.tx.send(RuntimeMessage::Shutdown);
            return;
        }
        // CLOACI-I-0140 (B1): when Python GC drops PyDefaultRunner this Drop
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

/// Python wrapper for WorkflowExecutionResult
#[pyclass(name = "WorkflowResult")]
pub struct PyWorkflowResult {
    inner: cloacina::executor::WorkflowExecutionResult,
}

#[pymethods]
impl PyWorkflowResult {
    #[getter]
    pub fn status(&self) -> String {
        format!("{:?}", self.inner.status)
    }

    #[getter]
    pub fn start_time(&self) -> String {
        self.inner.start_time.to_rfc3339()
    }

    #[getter]
    pub fn end_time(&self) -> Option<String> {
        self.inner.end_time.map(|t| t.to_rfc3339())
    }

    #[getter]
    pub fn final_context(&self) -> PyContext {
        let new_context = self.inner.final_context.clone_data();
        PyContext::from_rust_context(new_context)
    }

    #[getter]
    pub fn error_message(&self) -> Option<&str> {
        self.inner.error_message.as_deref()
    }

    pub fn __repr__(&self) -> String {
        format!(
            "WorkflowResult(status={}, error={})",
            self.status(),
            self.error_message().unwrap_or("None")
        )
    }
}

impl PyWorkflowResult {
    pub fn from_result(result: cloacina::executor::WorkflowExecutionResult) -> Self {
        PyWorkflowResult { inner: result }
    }
}

// ============================================================================
// Internal helpers — event loop, constructor, dict conversion
// ============================================================================

/// Parse a schedule ID string into a UniversalUuid.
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

/// Convert a cron Schedule to a Python dict.
fn schedule_to_cron_dict(
    schedule: cloacina::models::schedule::Schedule,
    py: Python,
) -> PyResult<Py<PyAny>> {
    let dict = pyo3::types::PyDict::new(py);
    dict.set_item("id", schedule.id.to_string())?;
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

/// Convert a trigger Schedule to a Python dict.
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

/// Convert a ReactorSubscription to a Python dict (CLOACI-I-0100 / T-0600).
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
    // CLOACI-T-0922 — predicate health. `list_reactor_subscriptions` is the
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

/// Convert a cron ScheduleExecution to a Python dict.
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

/// Convert a trigger ScheduleExecution to a Python dict.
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

/// The single event loop that dispatches RuntimeMessages to the DefaultRunner.
///
/// Previously this ~300-line match block was copy-pasted into each constructor.
async fn run_event_loop(
    runner: Arc<cloacina::DefaultRunner>,
    mut rx: mpsc::UnboundedReceiver<RuntimeMessage>,
) {
    use cloacina::executor::WorkflowExecutor;

    while let Some(message) = rx.recv().await {
        match message {
            RuntimeMessage::Execute {
                workflow_name,
                context,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = runner.execute(&workflow_name, context).await;
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::RegisterCronWorkflow {
                workflow_name,
                cron_expression,
                timezone,
                options,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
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
                });
            }
            RuntimeMessage::RegisterWorkflowInstance {
                workflow_name,
                instance_name,
                cron_expression,
                timezone,
                params_json,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = match serde_json::from_str::<
                        serde_json::Map<String, serde_json::Value>,
                    >(&params_json)
                    {
                        Ok(map) => {
                            let instance =
                                cloacina::workflow_instance::WorkflowInstance::from_resolved(
                                    workflow_name,
                                    map,
                                );
                            runner
                                .register_cron_workflow_instance(
                                    &instance,
                                    &instance_name,
                                    &cron_expression,
                                    &timezone,
                                )
                                .await
                                .map(|uuid| uuid.to_string())
                        }
                        Err(e) => Err(cloacina::executor::WorkflowExecutionError::Configuration {
                            message: format!("params must be a JSON object: {}", e),
                        }),
                    };
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::ListCronSchedules {
                enabled_only,
                limit,
                offset,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = runner
                        .list_cron_schedules(enabled_only, limit, offset)
                        .await;
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::SetCronScheduleEnabled {
                schedule_id,
                enabled,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = match parse_schedule_id(&schedule_id) {
                        Ok(id) => runner.set_cron_schedule_enabled(id, enabled).await,
                        Err(e) => Err(e),
                    };
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::DeleteCronSchedule {
                schedule_id,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = match parse_schedule_id(&schedule_id) {
                        Ok(id) => runner.delete_cron_schedule(id).await,
                        Err(e) => Err(e),
                    };
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::GetCronSchedule {
                schedule_id,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = match parse_schedule_id(&schedule_id) {
                        Ok(id) => runner.get_cron_schedule(id).await,
                        Err(e) => Err(e),
                    };
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::UpdateCronSchedule {
                schedule_id,
                cron_expression,
                timezone,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = match parse_schedule_id(&schedule_id) {
                        Ok(id) => {
                            runner
                                .update_cron_schedule(id, Some(&cron_expression), Some(&timezone))
                                .await
                        }
                        Err(e) => Err(e),
                    };
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::GetCronExecutionHistory {
                schedule_id,
                limit,
                offset,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = match parse_schedule_id(&schedule_id) {
                        Ok(id) => runner.get_cron_execution_history(id, limit, offset).await,
                        Err(e) => Err(e),
                    };
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::GetCronExecutionStats { since, response_tx } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = runner.get_cron_execution_stats(since).await;
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::ListTriggerSchedules {
                enabled_only,
                limit,
                offset,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    // One query for both modes, so `limit` and `offset`
                    // apply with `enabled_only` too (CLOACINA-T-1214).
                    let result = runner
                        .dal()
                        .schedule()
                        .list(Some("trigger"), enabled_only, limit, offset)
                        .await;
                    let _ = response_tx.send(result.map_err(|e| {
                        cloacina::executor::WorkflowExecutionError::Configuration {
                            message: e.to_string(),
                        }
                    }));
                });
            }
            RuntimeMessage::GetTriggerSchedule {
                trigger_name,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let dal = runner.dal();
                    let result = dal.schedule().get_by_trigger_name(&trigger_name).await;
                    let _ = response_tx.send(result.map_err(|e| {
                        cloacina::executor::WorkflowExecutionError::Configuration {
                            message: e.to_string(),
                        }
                    }));
                });
            }
            RuntimeMessage::SetTriggerEnabled {
                trigger_name,
                enabled,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = async {
                        match runner.unified_scheduler().await {
                            Some(scheduler) => {
                                if enabled {
                                    scheduler.enable_trigger(&trigger_name).await
                                } else {
                                    scheduler.disable_trigger(&trigger_name).await
                                }
                            }
                            _ => {
                                let dal = runner.dal();
                                if let Some(schedule) =
                                    dal.schedule().get_by_trigger_name(&trigger_name).await?
                                {
                                    if enabled {
                                        dal.schedule().enable(schedule.id).await
                                    } else {
                                        dal.schedule().disable(schedule.id).await
                                    }
                                } else {
                                    Ok(())
                                }
                            }
                        }
                    }
                    .await;
                    let _ = response_tx.send(result.map_err(|e| {
                        cloacina::executor::WorkflowExecutionError::Configuration {
                            message: e.to_string(),
                        }
                    }));
                });
            }
            RuntimeMessage::GetTriggerExecutionHistory {
                trigger_name,
                limit,
                offset,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let dal = runner.dal();
                    let result = async {
                        let schedule_opt = dal
                            .schedule()
                            .get_by_trigger_name(&trigger_name)
                            .await
                            .map_err(|e| {
                                cloacina::executor::WorkflowExecutionError::Configuration {
                                    message: e.to_string(),
                                }
                            })?;
                        if let Some(schedule) = schedule_opt {
                            dal.schedule_execution()
                                .list_by_schedule(schedule.id, limit, offset)
                                .await
                                .map_err(|e| {
                                    cloacina::executor::WorkflowExecutionError::Configuration {
                                        message: e.to_string(),
                                    }
                                })
                        } else {
                            Ok(vec![])
                        }
                    }
                    .await;
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::SubscribeWorkflowToReactor {
                reactor,
                workflow,
                tenant,
                predicate,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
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
                });
            }
            RuntimeMessage::UnsubscribeWorkflowFromReactor {
                reactor,
                workflow,
                tenant,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = runner
                        .unsubscribe_workflow_from_reactor(&reactor, &workflow, tenant.as_deref())
                        .await;
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::ListReactorSubscriptions {
                tenant,
                response_tx,
            } => {
                let runner = runner.clone();
                tokio::spawn(async move {
                    let result = runner.list_reactor_subscriptions(tenant.as_deref()).await;
                    let _ = response_tx.send(result);
                });
            }
            RuntimeMessage::Shutdown => {
                info!("Received shutdown signal");
                break;
            }
        }
    }
}

/// Make the `@cloaca.trigger` poll triggers of an embedded application poll
/// (CLOACINA-T-1236).
///
/// The decorator records each trigger in `PYTHON_TRIGGER_REGISTRY`. The
/// package loader drains it for a package; in an embedded application this
/// runner does: each recorded trigger goes into the runner's runtime. Then
/// each runtime trigger with a workflow (`on=`) and no cron expression gets a
/// trigger schedule, which the scheduler polls. A schedule that exists keeps
/// its `enabled` flag. Each one with a cron expression gets a cron schedule
/// for its workflow (CLOACINA-T-1268). A trigger declared after the runner is
/// built is not seen by this runner.
async fn register_embedded_python_triggers(
    runner: &cloacina::DefaultRunner,
) -> Result<(), cloacina::executor::WorkflowExecutionError> {
    use cloacina::database::universal_types::UniversalBool;
    use cloacina::models::schedule::NewSchedule;

    let runtime = runner.runtime();
    Python::attach(|_py| {
        for def in crate::trigger::drain_python_triggers() {
            let wrapper = def.to_trigger();
            runtime.register_trigger(def.name.clone(), move || wrapper.clone());
        }
    });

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
        if let Some(existing) = existing {
            schedule.enabled = Some(existing.enabled);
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

/// Register the cron schedule of an embedded cron trigger through the
/// runner's declared-cron upsert, as the package loader does for a packaged
/// one (CLOACINA-T-1268): one schedule per workflow, expression and timezone,
/// so a runner started again keeps the schedule it made. A trigger that cannot
/// be registered (cron scheduling off, a wrong value) is logged and skipped.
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
        Ok(id) => info!(
            "Registered embedded Python cron trigger '{}' for workflow '{}' \
             (cron='{}', timezone='{}', id={})",
            name, workflow, cron, timezone, id
        ),
        Err(e) => warn!(
            "Embedded cron trigger '{}' for workflow '{}' is not registered: {}",
            name, workflow, e
        ),
    }
}

/// Build a runner, then register the embedded Python triggers (CLOACINA-T-1236).
async fn build_with_embedded_triggers(
    builder: cloacina::DefaultRunnerBuilder,
) -> Result<cloacina::DefaultRunner, cloacina::executor::WorkflowExecutionError> {
    let runner = builder.build().await?;
    register_embedded_python_triggers(&runner).await?;
    Ok(runner)
}

/// Spawn a background thread running a Tokio runtime with a DefaultRunner
/// and wire it to an mpsc event loop.
///
/// `create_runner` is called inside the thread with a reference to the Tokio
/// runtime so it can block_on async DefaultRunner constructors.
///
/// CLOACI-I-0140: takes `py` so the init wait can RELEASE THE GIL. This was
/// the reproduced scenario-flake deadlock (1-in-~25 locally): the constructor
/// pymethod held the GIL through `init_rx.blocking_recv()` while
/// `create_runner`'s background services raced to their first `with_gil`
/// (task-factory clone_refs at materialization, or flushing the previous
/// test's deferred decrefs) BEFORE sending init — classic AB-BA. The blocked
/// C call on the main thread also silenced pytest-timeout's SIGALRM, turning
/// the deadlock into the CI "hang" class (T-0622).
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
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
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
        // CLOACI-I-0136: deliberately NOT crate::gil::py_block_on — this is a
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
    // CLOACI-I-0140: register for the atexit drain (prune dead entries while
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

/// Python wrapper for DefaultRunner
#[pyclass(name = "DefaultRunner")]
pub struct PyDefaultRunner {
    runtime_handle: Arc<Mutex<AsyncRuntimeHandle>>,
}

/// Internal (non-Python) helpers.
impl PyDefaultRunner {
    /// Send a message to the runtime thread and block until a response arrives.
    ///
    /// Releases the GIL while waiting so Python threads can proceed.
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
    /// Create a new DefaultRunner with database connection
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

    /// Create a new DefaultRunner with custom configuration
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

    /// Create a new DefaultRunner with PostgreSQL schema-based multi-tenancy
    ///
    /// Each tenant gets their own schema with independent tables, migrations,
    /// and data. Requires a PostgreSQL database.
    ///
    /// # Arguments
    /// * `database_url` - PostgreSQL connection string
    /// * `schema` - Schema name for tenant isolation (alphanumeric + underscores only)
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

    /// Execute a workflow by name with context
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

    /// Shutdown the runner and cleanup resources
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

    /// Register a cron workflow for automatic execution at scheduled times
    ///
    /// # Arguments
    /// * `workflow_name` - Name of the workflow to execute
    /// * `cron_expression` - Standard cron expression (e.g., "0 2 * * *")
    /// * `timezone` - Timezone for cron interpretation (e.g., "UTC")
    ///
    /// # Returns
    /// * Schedule ID as a string
    /// Register a NAMED, PARAMETERIZED cron instance (CLOACI-I-0116):
    /// `params` (a dict) is the instance's fully-resolved bound parameters,
    /// merged into the context at every fire under flat top-level keys.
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

    /// List all cron schedules
    ///
    /// # Arguments
    /// * `enabled_only` - If True, only return enabled schedules
    /// * `limit` - Maximum number of schedules to return (default: 100)
    /// * `offset` - Number of schedules to skip (default: 0)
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

    /// Enable or disable a cron schedule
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

    /// Delete a cron schedule
    pub fn delete_cron_schedule(&self, schedule_id: String, py: Python) -> PyResult<()> {
        let (response_tx, response_rx) = oneshot::channel();
        let message = RuntimeMessage::DeleteCronSchedule {
            schedule_id,
            response_tx,
        };
        self.send_and_recv(message, response_rx, py, "Failed to delete cron schedule")
    }

    /// Get details of a specific cron schedule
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

    /// Update a cron schedule's expression and timezone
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

    /// Get execution history for a specific cron schedule
    ///
    /// # Arguments
    /// * `limit` - Maximum number of executions to return (default: 100)
    /// * `offset` - Number of executions to skip (default: 0)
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

    /// Get execution statistics for cron schedules
    ///
    /// # Arguments
    /// * `since` - Start time for statistics collection (ISO 8601 string)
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

    /// List all trigger schedules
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

    /// Get details of a specific trigger schedule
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

    /// Enable or disable a trigger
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

    /// Get execution history for a specific trigger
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
    // Reactor Subscription Management (CLOACI-I-0100 / T-0600)
    // ========================================================================

    /// Subscribe a workflow to a reactor's firings.
    ///
    /// Each future fire of `reactor` (within `tenant`) will dispatch
    /// `workflow` via the unified scheduler's reactor poll tick. The
    /// dispatched workflow's input context carries the boundary cache
    /// from the firing.
    ///
    /// Idempotent — calling twice with the same `(reactor, workflow,
    /// tenant)` upserts; a later call's `when` predicate replaces the
    /// earlier one's.
    ///
    /// # Arguments
    /// * `reactor` - The reactor name.
    /// * `workflow` - The workflow to dispatch on each firing.
    /// * `tenant` - Tenant scope. Defaults to `"public"` if omitted.
    /// * `when` - Optional CEL filter expression (CLOACI-T-0602). When
    ///   provided, the scheduler evaluates it against the firing payload
    ///   and only dispatches when it evaluates to true. The watermark
    ///   still advances when it evaluates to false. Variables available:
    ///   `payload` (dict, keys are boundary source names), `reactor`
    ///   (str), `tenant` (str). Invalid CEL is rejected immediately with
    ///   a ValueError — no row written.
    ///
    /// # Examples
    /// ```python
    /// # Unfiltered — fires on every firing.
    /// runner.subscribe_workflow_to_reactor("pricing", "alert")
    ///
    /// # Filtered — fires only when the boundary's `quote` source
    /// # carries a price above $100 in us-east.
    /// runner.subscribe_workflow_to_reactor(
    ///     "pricing", "alert",
    ///     when="payload.quote.price > 100 && payload.quote.region == 'us-east'",
    /// )
    /// ```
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

    /// Remove a workflow-to-reactor subscription.
    ///
    /// Returns True if a row was deleted, False if no subscription
    /// matched `(reactor, workflow, tenant)`.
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

    /// List enabled reactor subscriptions for a tenant.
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

    pub fn __repr__(&self) -> String {
        "DefaultRunner(thread_separated_async_runtime)".to_string()
    }

    pub fn __enter__(slf: PyRef<Self>) -> PyRef<Self> {
        slf
    }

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

    /// `:memory:` becomes a tempfile per runner (WAL + busy_timeout), so the
    /// background scheduler and the test never hit shared-cache table locks
    /// ("database table is locked") the way a `mode=memory&cache=shared` URI
    /// does (CLOACINA-T-0955).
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

    /// CLOACINA-T-1236: a `@cloaca.trigger` declared in an embedded
    /// application is polled by the runner and fires its workflow.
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

    /// CLOACINA-T-1268: an embedded `@cloaca.trigger(cron=..., on=...)`
    /// declared before the runner makes one cron schedule for its workflow,
    /// with what it declares; a runner started again on the same database
    /// makes no second one; a cron trigger declared after the runner is
    /// created makes none.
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

    /// CLOACINA-T-1020: the catch-up policy is set at registration, and a
    /// value that is not a policy is an error.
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
    // process-global workflow registry (CLOACI-T-0509 deleted it). End-to-end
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
