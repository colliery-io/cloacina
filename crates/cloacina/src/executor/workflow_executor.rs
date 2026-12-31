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

//! Workflow execution engine.
//!
//! This module holds the core of workflow execution: it runs workflows,
//! manages their lifecycle and handles their results. It supports
//! synchronous and asynchronous execution, status checks and errors.
//!
//! # Key Components
//!
//! - `WorkflowExecutor`: core trait, the interface of the execution engine
//! - `WorkflowExecution`: handle that manages an asynchronous workflow execution
//! - `WorkflowStatus`: the current state of a workflow
//! - `WorkflowExecutionResult`: the final outcome of a workflow execution
//! - `TaskResult`: the outcome of one task execution
//!
//! # Example
//!
//! ```rust,ignore
//! use cloacina::executor::WorkflowExecutor;
//! use cloacina::Context;
//!
//! async fn run_workflow(executor: &impl WorkflowExecutor) {
//!     let context = Context::new(serde_json::json!({}));
//!     match executor.execute("my_workflow", context).await {
//!         Ok(result) => println!("Workflow completed: {:?}", result),
//!         Err(e) => println!("Workflow failed: {}", e),
//!     }
//! }
//! ```

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::time::Duration;
use uuid::Uuid;

use crate::Context;
use crate::error::{ExecutorError, TaskError, ValidationError};
use crate::task::TaskState;

/// Callback trait that gets status updates while a workflow executes.
///
/// Implement this trait to get a notice for each status change of a workflow that runs.
/// Use it to show progress, to update a UI, or to start dependent actions.
pub trait StatusCallback: Send + Sync {
    /// The executor calls this each time the workflow status changes.
    ///
    /// # Arguments
    ///
    /// * `status` - The new status of the workflow
    fn on_status_change(&self, status: WorkflowStatus);
}

/// The outcome of one task execution in a workflow.
///
/// This struct holds details about the execution of a task: the
/// times, the status and any error message.
#[derive(Debug, Clone)]
pub struct TaskResult {
    /// Name of the task
    pub task_name: String,
    /// Final status of the task execution
    pub status: TaskState,
    /// When the task started
    pub start_time: Option<DateTime<Utc>>,
    /// When the task completed
    pub end_time: Option<DateTime<Utc>>,
    /// Total duration of the task execution
    pub duration: Option<Duration>,
    /// Number of attempts to execute the task
    pub attempt_count: i32,
    /// Error message if the task failed
    pub error_message: Option<String>,
}

/// Single error type for workflow execution operations.
///
/// This enum holds each error condition that can occur in a
/// workflow execution. Examples are database errors, a workflow that does not exist,
/// execution failures and timeouts.
#[derive(Debug, thiserror::Error)]
pub enum WorkflowExecutionError {
    /// The database connection failed.
    #[error("Database connection failed: {message}")]
    DatabaseConnection {
        /// The text of the error.
        message: String,
    },

    /// No workflow has this name.
    #[error("Workflow not found: {workflow_name}")]
    WorkflowNotFound {
        /// The name of the workflow.
        workflow_name: String,
    },

    /// The workflow execution failed.
    #[error("Workflow execution failed: {message}")]
    ExecutionFailed {
        /// The text of the error.
        message: String,
    },

    /// The execution did not complete within the time limit.
    #[error("Workflow timeout after {timeout_seconds}s")]
    Timeout {
        /// The time limit, in seconds.
        timeout_seconds: u64,
    },

    /// A validation error, from a [`ValidationError`].
    #[error("Validation error: {0}")]
    Validation(#[from] ValidationError),

    /// A task error, from a [`TaskError`].
    #[error("Task execution error: {0}")]
    TaskExecution(#[from] TaskError),

    /// An executor error, from an [`ExecutorError`].
    #[error("Executor error: {0}")]
    Executor(#[from] ExecutorError),

    /// The configuration is not valid.
    #[error("Configuration error: {message}")]
    Configuration {
        /// The text of the error.
        message: String,
    },
}

/// The current state of a workflow execution.
///
/// A workflow goes through these states in its lifecycle:
/// Pending -> Running -> (Completed | Failed | Cancelled)
///                    <-> Paused (can go back to Running)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowStatus {
    /// Workflow waits in the queue and has not started
    Pending,
    /// Workflow executes now
    Running,
    /// Workflow completed successfully
    Completed,
    /// Workflow failed during execution
    Failed,
    /// Workflow stopped on a cancel before completion
    Cancelled,
    /// Workflow has paused and can resume
    Paused,
}

impl WorkflowStatus {
    /// Tells if this status is a terminal state.
    ///
    /// From a terminal state, the workflow cannot go to another state.
    ///
    /// # Returns
    ///
    /// `true` for Completed, Failed or Cancelled
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            WorkflowStatus::Completed | WorkflowStatus::Failed | WorkflowStatus::Cancelled
        )
    }
}

/// The complete result of a workflow execution.
///
/// This struct holds all the information about a completed workflow execution:
/// the times, the final context and the results of all tasks.
#[derive(Debug)]
pub struct WorkflowExecutionResult {
    /// Unique ID of this execution
    pub execution_id: Uuid,
    /// Name of the workflow
    pub workflow_name: String,
    /// Final status of the workflow
    pub status: WorkflowStatus,
    /// When the workflow started
    pub start_time: DateTime<Utc>,
    /// When the workflow completed
    pub end_time: Option<DateTime<Utc>>,
    /// Total duration of the workflow execution
    pub duration: Option<Duration>,
    /// Final state of the execution context
    pub final_context: Context<serde_json::Value>,
    /// Results of all tasks in the workflow
    pub task_results: Vec<TaskResult>,
    /// Error message if the workflow failed
    pub error_message: Option<String>,
}

/// Handle that manages an asynchronous workflow execution.
///
/// This struct has methods to watch and control a workflow execution that runs.
/// Use it to check the status, to wait for completion, or to cancel the execution.
pub struct WorkflowExecution {
    /// Unique ID of this execution
    pub execution_id: Uuid,
    /// Name of the workflow that executes
    pub workflow_name: String,
    executor: crate::runner::DefaultRunner,
}

impl WorkflowExecution {
    /// Creates a new workflow execution handle.
    ///
    /// # Arguments
    ///
    /// * `execution_id` - Unique ID of the execution
    /// * `workflow_name` - Name of the workflow that executes
    /// * `executor` - The runner that manages this execution
    pub fn new(
        execution_id: Uuid,
        workflow_name: String,
        executor: crate::runner::DefaultRunner,
    ) -> Self {
        Self {
            execution_id,
            workflow_name,
            executor,
        }
    }

    /// Waits until the workflow execution completes.
    ///
    /// This method waits until the workflow reaches a terminal state.
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowExecutionResult)` - The final result of the workflow execution
    /// * `Err(WorkflowExecutionError)` - If the execution fails or has an error
    ///
    /// # Errors
    /// Returns the error of the runner when it cannot read the status or the result of the
    /// execution.
    pub async fn wait_for_completion(
        self,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
        self.wait_for_completion_with_timeout(None).await
    }

    /// Waits for completion, with an optional time limit.
    ///
    /// # Arguments
    ///
    /// * `timeout` - Optional time limit for the wait
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowExecutionResult)` - The final result of the workflow execution
    /// * `Err(WorkflowExecutionError)` - If the execution fails, passes the time limit, or has an error
    ///
    /// # Errors
    /// Returns `Timeout` when the wait passes `timeout`.
    /// Returns the error of the runner when it cannot read the status or the result of the
    /// execution.
    pub async fn wait_for_completion_with_timeout(
        self,
        timeout: Option<Duration>,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
        let start_time = std::time::Instant::now();

        loop {
            // Check timeout
            if let Some(timeout_duration) = timeout
                && start_time.elapsed() > timeout_duration
            {
                return Err(WorkflowExecutionError::Timeout {
                    timeout_seconds: timeout_duration.as_secs(),
                });
            }

            // Check status
            match self
                .executor
                .get_execution_status(self.execution_id)
                .await?
            {
                status if status.is_terminal() => {
                    return self.executor.get_execution_result(self.execution_id).await;
                }
                _ => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }

    /// Gets the current status of the workflow execution.
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowStatus)` - The current status of the execution
    /// * `Err(WorkflowExecutionError)` - If the executor cannot read the status
    ///
    /// # Errors
    /// Returns the error of the runner when it cannot read the status.
    pub async fn get_status(&self) -> Result<WorkflowStatus, WorkflowExecutionError> {
        self.executor.get_execution_status(self.execution_id).await
    }

    /// Cancels the workflow execution.
    ///
    /// The execution and each of its tasks that has not ended go `Cancelled`.
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the cancel succeeded
    /// * `Err(WorkflowExecutionError)` - If the cancel failed
    ///
    /// # Errors
    /// Returns the error of the runner when the cancel fails, or when the
    /// execution has already ended. The message then names its status.
    pub async fn cancel(&self) -> Result<(), WorkflowExecutionError> {
        self.executor.cancel_execution(self.execution_id).await
    }

    /// Pauses the workflow execution.
    ///
    /// While the execution pauses, the scheduler schedules no new tasks, but tasks
    /// that already run complete normally. You can resume the workflow later.
    ///
    /// # Arguments
    ///
    /// * `reason` - Optional reason for the pause
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the pause succeeded
    /// * `Err(WorkflowExecutionError)` - If the pause failed
    ///
    /// # Errors
    /// Returns the error of the runner when the pause fails, or when the
    /// execution is not `Pending` or `Running`. The message then names its status.
    pub async fn pause(&self, reason: Option<&str>) -> Result<(), WorkflowExecutionError> {
        self.executor
            .pause_execution(self.execution_id, reason)
            .await
    }

    /// Resumes a paused workflow execution.
    ///
    /// The scheduler schedules tasks for this workflow again on the next
    /// poll cycle.
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the resume succeeded
    /// * `Err(WorkflowExecutionError)` - If the resume failed
    ///
    /// # Errors
    /// Returns the error of the runner when the resume fails, or when the
    /// execution is not `Paused`. The message then names its status.
    pub async fn resume(&self) -> Result<(), WorkflowExecutionError> {
        self.executor.resume_execution(self.execution_id).await
    }
}

/// Core trait that defines the interface of a workflow execution engine.
///
/// This trait gives the basic operations to execute and manage
/// workflows. An implementation handles the execution
/// logic, the state and the errors.
#[async_trait]
pub trait WorkflowExecutor: Send + Sync {
    /// Executes a workflow and waits until it completes.
    ///
    /// # Arguments
    ///
    /// * `workflow_name` - Name of the workflow to execute
    /// * `context` - First context of the workflow execution
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowExecutionResult)` - The final result of the workflow execution
    /// * `Err(WorkflowExecutionError)` - If the execution fails or has an error
    async fn execute(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError>;

    /// Executes a workflow asynchronously.
    ///
    /// This method returns immediately with a handle to the execution.
    /// The caller can use the handle to watch the progress.
    ///
    /// # Arguments
    ///
    /// * `workflow_name` - Name of the workflow to execute
    /// * `context` - First context of the workflow execution
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowExecution)` - Handle to the execution
    /// * `Err(WorkflowExecutionError)` - If the execution cannot start
    async fn execute_async(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
    ) -> Result<WorkflowExecution, WorkflowExecutionError>;

    /// [`execute_async`](Self::execute_async) for an execution that asks for a
    /// workflow priority (CLOACINA-T-1045).
    ///
    /// Returns the handle and the priority: the one asked for and the one given. The default
    /// implementation ignores the priority and runs at the default priority. An
    /// executor that orders its work by priority overrides it.
    async fn execute_async_with_priority(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        _priority: crate::execution_planner::RunPriority,
    ) -> Result<(WorkflowExecution, cloacina_api_types::PriorityGrant), WorkflowExecutionError>
    {
        let execution = self.execute_async(workflow_name, context).await?;
        Ok((
            execution,
            cloacina_api_types::PriorityGrant::unlimited(cloacina_api_types::DEFAULT_PRIORITY),
        ))
    }

    /// [`execute_async_with_priority`](Self::execute_async_with_priority)
    /// for an execution that a trigger fires (CLOACINA-T-1307). When the caller gives
    /// a `cursor`, the executor saves it on the schedule row of the trigger, in the
    /// transaction that creates the execution. So a fire that fails keeps the old cursor.
    ///
    /// The default implementation has no such transaction. It runs the
    /// workflow when `cursor` is `None`, and refuses the fire when it is
    /// `Some`. So it never drops a cursor, and never saves one apart from its execution.
    /// An executor that creates executions in the database overrides it.
    async fn execute_async_saving_cursor(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        priority: crate::execution_planner::RunPriority,
        cursor: Option<crate::trigger::CursorSave>,
    ) -> Result<(WorkflowExecution, cloacina_api_types::PriorityGrant), WorkflowExecutionError>
    {
        if cursor.is_some() {
            return Err(WorkflowExecutionError::ExecutionFailed {
                message: "this executor cannot save a trigger cursor with the run".to_string(),
            });
        }
        self.execute_async_with_priority(workflow_name, context, priority)
            .await
    }

    /// [`execute_async_saving_cursor`](Self::execute_async_saving_cursor) for a
    /// fire that the caller can send again (CLOACINA-T-1747). `run_id` is the
    /// id of the execution. When an execution with this id is there already,
    /// the method returns its handle and starts nothing. So a fire whose
    /// first start got recorded and then failed starts one execution.
    ///
    /// The scheduler sends a fire again only after a
    /// [`WorkflowExecutionError::Validation`] with a database error, or after
    /// a [`WorkflowExecutionError::WorkflowNotFound`].
    ///
    /// The default implementation ignores `run_id`: each call starts an
    /// execution. An executor that overrides it must keep the rule of the id.
    async fn execute_async_as(
        &self,
        _run_id: Uuid,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        priority: crate::execution_planner::RunPriority,
        cursor: Option<crate::trigger::CursorSave>,
    ) -> Result<WorkflowExecution, WorkflowExecutionError> {
        self.execute_async_saving_cursor(workflow_name, context, priority, cursor)
            .await
            .map(|(execution, _)| execution)
    }

    /// [`execute`](Self::execute) for a lost cron fire (CLOACINA-T-1765):
    /// starts the workflow as the execution `run_id` at `priority`, and waits
    /// until it completes. When an execution with this id is there already,
    /// the method starts nothing and waits for that one.
    ///
    /// The default implementation ignores `run_id` and `priority`: each call
    /// starts an execution. An executor that overrides it must keep the rule
    /// of the id.
    ///
    /// # Errors
    /// Returns an error when the execution cannot start, or when the executor
    /// cannot read its result.
    async fn execute_as(
        &self,
        _run_id: Uuid,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        _priority: crate::execution_planner::RunPriority,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
        self.execute(workflow_name, context).await
    }

    /// Gets the current status of an execution that runs.
    ///
    /// # Arguments
    ///
    /// * `execution_id` - ID of the execution to check
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowStatus)` - Current status of the execution
    /// * `Err(WorkflowExecutionError)` - If the executor cannot read the status
    async fn get_execution_status(
        &self,
        execution_id: Uuid,
    ) -> Result<WorkflowStatus, WorkflowExecutionError>;

    /// Gets the final result of a completed execution.
    ///
    /// # Arguments
    ///
    /// * `execution_id` - ID of the execution
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowExecutionResult)` - The final result of the execution
    /// * `Err(WorkflowExecutionError)` - If the executor cannot read the result
    async fn get_execution_result(
        &self,
        execution_id: Uuid,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError>;

    /// Cancels an execution that runs.
    ///
    /// # Arguments
    ///
    /// * `execution_id` - ID of the execution to cancel
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the cancel succeeded
    /// * `Err(WorkflowExecutionError)` - If the cancel failed (e.g., the workflow has already ended)
    async fn cancel_execution(&self, execution_id: Uuid) -> Result<(), WorkflowExecutionError>;

    /// Pauses a workflow execution that runs.
    ///
    /// While the execution pauses, the scheduler schedules no new tasks, but tasks
    /// that already run complete normally. You can resume the workflow later.
    ///
    /// # Arguments
    ///
    /// * `execution_id` - ID of the execution to pause
    /// * `reason` - Optional reason for the pause
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the pause succeeded
    /// * `Err(WorkflowExecutionError)` - If the pause failed (e.g., the workflow does not run)
    async fn pause_execution(
        &self,
        execution_id: Uuid,
        reason: Option<&str>,
    ) -> Result<(), WorkflowExecutionError>;

    /// Resumes a paused workflow execution.
    ///
    /// The scheduler schedules tasks for this workflow again on the next
    /// poll cycle.
    ///
    /// # Arguments
    ///
    /// * `execution_id` - ID of the execution to resume
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the resume succeeded
    /// * `Err(WorkflowExecutionError)` - If the resume failed (e.g., the workflow has not paused)
    async fn resume_execution(&self, execution_id: Uuid) -> Result<(), WorkflowExecutionError>;

    /// Executes a workflow and sends status updates to a callback.
    ///
    /// # Arguments
    ///
    /// * `workflow_name` - Name of the workflow to execute
    /// * `context` - First context of the workflow execution
    /// * `callback` - Callback that gets the status updates
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowExecutionResult)` - The final result of the workflow execution
    /// * `Err(WorkflowExecutionError)` - If the execution fails or has an error
    async fn execute_with_callback(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        callback: Box<dyn StatusCallback>,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError>;

    /// Lists recent workflow executions.
    ///
    /// # Returns
    ///
    /// * `Ok(Vec<WorkflowExecutionResult>)` - List of recent execution results
    /// * `Err(WorkflowExecutionError)` - If the executor cannot read the list
    async fn list_executions(&self)
    -> Result<Vec<WorkflowExecutionResult>, WorkflowExecutionError>;

    /// Shuts down the executor and its background services.
    ///
    /// Call this method before the application exits, so that the executor
    /// cleans up its resources.
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the shutdown succeeded
    /// * `Err(WorkflowExecutionError)` - If the shutdown failed
    async fn shutdown(&self) -> Result<(), WorkflowExecutionError>;
}

impl WorkflowStatus {
    /// Parses a `WorkflowStatus` from its string form.
    ///
    /// It can fail: an unknown string returns `Err(value)` with
    /// that input. COLLIERY-I-0109 / COR-18: callers must
    /// show unknown statuses explicitly. They must not silently change
    /// them to `Failed`, which once hid schema drift.
    ///
    /// # Errors
    /// Returns the input string when it is not a known status name.
    pub fn parse_status(s: &str) -> Result<Self, String> {
        match s {
            "Pending" => Ok(WorkflowStatus::Pending),
            "Running" => Ok(WorkflowStatus::Running),
            "Completed" => Ok(WorkflowStatus::Completed),
            "Failed" => Ok(WorkflowStatus::Failed),
            "Cancelled" => Ok(WorkflowStatus::Cancelled),
            "Paused" => Ok(WorkflowStatus::Paused),
            other => Err(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    // -----------------------------------------------------------------------
    // WorkflowStatus tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_workflow_status_is_terminal() {
        assert!(WorkflowStatus::Completed.is_terminal());
        assert!(WorkflowStatus::Failed.is_terminal());
        assert!(WorkflowStatus::Cancelled.is_terminal());
    }

    #[test]
    fn test_workflow_status_is_not_terminal() {
        assert!(!WorkflowStatus::Pending.is_terminal());
        assert!(!WorkflowStatus::Running.is_terminal());
        assert!(!WorkflowStatus::Paused.is_terminal());
    }

    #[test]
    fn test_workflow_status_parse_valid_round_trip() {
        // Round-trip every variant — COR-18 acceptance.
        for variant in [
            WorkflowStatus::Pending,
            WorkflowStatus::Running,
            WorkflowStatus::Completed,
            WorkflowStatus::Failed,
            WorkflowStatus::Cancelled,
            WorkflowStatus::Paused,
        ] {
            let s = format!("{:?}", variant);
            assert_eq!(
                WorkflowStatus::parse_status(&s).expect("variant must round-trip"),
                variant,
                "round-trip failed for {:?}",
                variant
            );
        }
    }

    #[test]
    fn test_workflow_status_parse_invalid_is_err() {
        // COR-18: unknown strings must surface as Err, not silently
        // coerce to Failed (which used to mask DB schema drift).
        assert!(WorkflowStatus::parse_status("garbage").is_err());
        assert!(WorkflowStatus::parse_status("").is_err());
        assert!(WorkflowStatus::parse_status("running").is_err()); // case-sensitive
        assert_eq!(
            WorkflowStatus::parse_status("garbage").unwrap_err(),
            "garbage"
        );
    }

    #[test]
    fn test_workflow_status_eq() {
        assert_eq!(WorkflowStatus::Running, WorkflowStatus::Running);
        assert_ne!(WorkflowStatus::Running, WorkflowStatus::Pending);
    }

    #[test]
    fn test_workflow_status_clone() {
        let status = WorkflowStatus::Paused;
        let cloned = status.clone();
        assert_eq!(status, cloned);
    }

    #[test]
    fn test_workflow_status_debug() {
        let debug_str = format!("{:?}", WorkflowStatus::Running);
        assert_eq!(debug_str, "Running");
    }

    // -----------------------------------------------------------------------
    // WorkflowExecutionError tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_workflow_error_display_database_connection() {
        let err = WorkflowExecutionError::DatabaseConnection {
            message: "connection refused".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "Database connection failed: connection refused"
        );
    }

    #[test]
    fn test_workflow_error_display_workflow_not_found() {
        let err = WorkflowExecutionError::WorkflowNotFound {
            workflow_name: "my_workflow".to_string(),
        };
        assert_eq!(err.to_string(), "Workflow not found: my_workflow");
    }

    #[test]
    fn test_workflow_error_display_execution_failed() {
        let err = WorkflowExecutionError::ExecutionFailed {
            message: "something broke".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "Workflow execution failed: something broke"
        );
    }

    #[test]
    fn test_workflow_error_display_timeout() {
        let err = WorkflowExecutionError::Timeout {
            timeout_seconds: 300,
        };
        assert_eq!(err.to_string(), "Workflow timeout after 300s");
    }

    #[test]
    fn test_workflow_error_display_configuration() {
        let err = WorkflowExecutionError::Configuration {
            message: "bad config".to_string(),
        };
        assert_eq!(err.to_string(), "Configuration error: bad config");
    }

    // -----------------------------------------------------------------------
    // TaskResult tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_task_result_construction() {
        let now = Utc::now();
        let result = TaskResult {
            task_name: "extract".to_string(),
            status: TaskState::Completed {
                completion_time: now,
            },
            start_time: Some(now),
            end_time: Some(now),
            duration: Some(Duration::from_secs(5)),
            attempt_count: 1,
            error_message: None,
        };
        assert_eq!(result.task_name, "extract");
        assert_eq!(result.attempt_count, 1);
        assert!(result.error_message.is_none());
    }

    #[test]
    fn test_task_result_with_error() {
        let result = TaskResult {
            task_name: "transform".to_string(),
            status: TaskState::Failed {
                error: "division by zero".to_string(),
                failure_time: Utc::now(),
            },
            start_time: None,
            end_time: None,
            duration: None,
            attempt_count: 3,
            error_message: Some("division by zero".to_string()),
        };
        assert_eq!(result.error_message.as_deref(), Some("division by zero"));
        assert_eq!(result.attempt_count, 3);
    }

    #[test]
    fn test_task_result_clone() {
        let result = TaskResult {
            task_name: "load".to_string(),
            status: TaskState::Pending,
            start_time: None,
            end_time: None,
            duration: None,
            attempt_count: 0,
            error_message: None,
        };
        let cloned = result.clone();
        assert_eq!(cloned.task_name, result.task_name);
    }

    // -----------------------------------------------------------------------
    // WorkflowExecutionResult tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_workflow_result_construction() {
        let result = WorkflowExecutionResult {
            execution_id: Uuid::new_v4(),
            workflow_name: "etl_pipeline".to_string(),
            status: WorkflowStatus::Completed,
            start_time: Utc::now(),
            end_time: Some(Utc::now()),
            duration: Some(Duration::from_secs(10)),
            final_context: Context::new(),
            task_results: vec![],
            error_message: None,
        };
        assert_eq!(result.workflow_name, "etl_pipeline");
        assert_eq!(result.status, WorkflowStatus::Completed);
        assert!(result.error_message.is_none());
        assert!(result.task_results.is_empty());
    }

    #[test]
    fn test_workflow_result_with_tasks() {
        let task1 = TaskResult {
            task_name: "step_1".to_string(),
            status: TaskState::Completed {
                completion_time: Utc::now(),
            },
            start_time: None,
            end_time: None,
            duration: Some(Duration::from_secs(2)),
            attempt_count: 1,
            error_message: None,
        };
        let task2 = TaskResult {
            task_name: "step_2".to_string(),
            status: TaskState::Failed {
                error: "oops".to_string(),
                failure_time: Utc::now(),
            },
            start_time: None,
            end_time: None,
            duration: Some(Duration::from_secs(1)),
            attempt_count: 2,
            error_message: Some("oops".to_string()),
        };
        let result = WorkflowExecutionResult {
            execution_id: Uuid::new_v4(),
            workflow_name: "two_step".to_string(),
            status: WorkflowStatus::Failed,
            start_time: Utc::now(),
            end_time: Some(Utc::now()),
            duration: Some(Duration::from_secs(3)),
            final_context: Context::new(),
            task_results: vec![task1, task2],
            error_message: Some("step_2 failed".to_string()),
        };
        assert_eq!(result.task_results.len(), 2);
        assert_eq!(result.task_results[0].task_name, "step_1");
        assert_eq!(result.task_results[1].task_name, "step_2");
    }

    #[test]
    fn test_workflow_result_debug() {
        let result = WorkflowExecutionResult {
            execution_id: Uuid::new_v4(),
            workflow_name: "debug_wf".to_string(),
            status: WorkflowStatus::Running,
            start_time: Utc::now(),
            end_time: None,
            duration: None,
            final_context: Context::new(),
            task_results: vec![],
            error_message: None,
        };
        let debug_str = format!("{:?}", result);
        assert!(debug_str.contains("WorkflowExecutionResult"));
        assert!(debug_str.contains("debug_wf"));
    }
}
