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

//! WorkflowExecutor trait implementation for DefaultRunner.
//!
//! This module gives the core workflow execution functions: synchronous and
//! asynchronous execution, status queries and result retrieval.

use async_trait::async_trait;
use std::time::Duration;
use uuid::Uuid;

use crate::Context;
use crate::UniversalUuid;
use crate::dal::DAL;
use crate::error::ValidationError;
use crate::executor::result_handler::retry_transient;
use crate::executor::workflow_executor::{
    WorkflowExecution, WorkflowExecutionError, WorkflowExecutionResult, WorkflowExecutor,
    WorkflowStatus,
};

use super::DefaultRunner;

/// The error of a pause or a resume: the text of a refusal as it is, and each
/// other error after `failed`.
fn refusal_or(failed: &str, error: ValidationError) -> WorkflowExecutionError {
    let message = match error {
        ValidationError::ExecutionFailed { message } => message,
        other => format!("{failed}: {other}"),
    };
    WorkflowExecutionError::ExecutionFailed { message }
}

impl DefaultRunner {
    /// Waits until the execution ends, also by a cancel, or until the time
    /// limit of the configuration, and gives its result.
    async fn wait_for_end(
        &self,
        execution_id: Uuid,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
        let start_time = std::time::Instant::now();
        let dal = DAL::new(self.database.clone());

        loop {
            // Check timeout
            if let Some(timeout) = self.config.workflow_timeout()
                && start_time.elapsed() > timeout
            {
                return Err(WorkflowExecutionError::Timeout {
                    timeout_seconds: timeout.as_secs(),
                });
            }

            // Check status — retried on transient DB contention so a single
            // sqlite-busy read doesn't abort a wait that would have succeeded.
            let execution = retry_transient(5, Duration::from_millis(100), || async {
                dal.workflow_execution()
                    .get_by_id(UniversalUuid(execution_id))
                    .await
            })
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to check execution status: {}", e),
            })?;

            match execution.status.as_str() {
                "Completed" | "Failed" | "Cancelled" => {
                    return self.build_workflow_result(execution_id).await;
                }
                _ => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }
}

/// Implementation of WorkflowExecutor trait for DefaultRunner
///
/// This implementation gives the core workflow execution functions:
/// - Synchronous and asynchronous execution
/// - Status queries and result retrieval
/// - Execution cancellation
/// - Execution lists and management
#[async_trait]
impl WorkflowExecutor for DefaultRunner {
    /// Executes a workflow synchronously and waits for completion
    ///
    /// # Arguments
    /// * `workflow_name` - Name of the workflow to execute
    /// * `context` - Initial context for the workflow
    ///
    /// # Returns
    /// * `Result<WorkflowExecutionResult, WorkflowExecutionError>` - The execution result or an error
    ///
    /// This method blocks until the workflow completes or times out.
    async fn execute(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
        // Schedule execution. COLLIERY-I-0139: the entry write (execution +
        // task_executions rows) is retried on transient sqlite busy/locked —
        // same contention class as the executor's terminal-state writes.
        let execution_id = retry_transient(5, Duration::from_millis(100), || {
            self.scheduler
                .schedule_workflow_execution(workflow_name, context.clone_data())
        })
        .await
        .map_err(|e| WorkflowExecutionError::ExecutionFailed {
            message: format!("Failed to schedule workflow: {}", e),
        })?;

        self.wait_for_end(execution_id).await
    }

    /// Executes a workflow asynchronously
    ///
    /// # Arguments
    /// * `workflow_name` - Name of the workflow to execute
    /// * `context` - Initial context for the workflow
    ///
    /// # Returns
    /// * `Result<WorkflowExecution, WorkflowExecutionError>` - A handle to the execution or an error
    ///
    /// This method returns immediately with an execution handle. Use the
    /// handle to monitor the progress of the workflow.
    async fn execute_async(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
    ) -> Result<WorkflowExecution, WorkflowExecutionError> {
        // Schedule execution — retried on transient DB contention (see execute).
        let execution_id = retry_transient(5, Duration::from_millis(100), || {
            self.scheduler
                .schedule_workflow_execution(workflow_name, context.clone_data())
        })
        .await
        .map_err(|e| WorkflowExecutionError::ExecutionFailed {
            message: format!("Failed to schedule workflow: {}", e),
        })?;

        Ok(WorkflowExecution::new(
            execution_id,
            workflow_name.to_string(),
            self.clone(),
        ))
    }

    /// Executes a workflow asynchronously at the priority that the execution
    /// asks for (CLOACINA-T-1045). Returns the handle and the priority:
    /// asked and given.
    async fn execute_async_with_priority(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        priority: crate::execution_planner::RunPriority,
    ) -> Result<(WorkflowExecution, cloacina_api_types::PriorityGrant), WorkflowExecutionError>
    {
        self.execute_async_saving_cursor(workflow_name, context, priority, None)
            .await
    }

    /// Executes a workflow that a trigger fires. It saves the cursor of the
    /// trigger in the transaction that creates the execution (CLOACINA-T-1307).
    async fn execute_async_saving_cursor(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        priority: crate::execution_planner::RunPriority,
        cursor: Option<crate::trigger::CursorSave>,
    ) -> Result<(WorkflowExecution, cloacina_api_types::PriorityGrant), WorkflowExecutionError>
    {
        let (execution_id, grant) = retry_transient(5, Duration::from_millis(100), || {
            self.scheduler.schedule_workflow_execution_saving_cursor(
                workflow_name,
                context.clone_data(),
                priority,
                cursor.clone(),
            )
        })
        .await
        .map_err(|e| match e {
            crate::ValidationError::WorkflowNotFound(workflow_name) => {
                WorkflowExecutionError::WorkflowNotFound { workflow_name }
            }
            e => WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to schedule workflow: {}", e),
            },
        })?;

        Ok((
            WorkflowExecution::new(execution_id, workflow_name.to_string(), self.clone()),
            grant,
        ))
    }

    /// Executes a workflow that a trigger fires, as the execution `run_id`. It
    /// starts nothing when that execution is there already (CLOACINA-T-1747),
    /// or when a pause holds it (CLOACINA-T-1772).
    async fn execute_async_as(
        &self,
        run_id: Uuid,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        priority: crate::execution_planner::RunPriority,
        cursor: Option<crate::trigger::CursorSave>,
    ) -> Result<WorkflowExecution, WorkflowExecutionError> {
        let dal = DAL::new(self.database.clone());
        retry_transient(5, Duration::from_millis(100), || async {
            match dal.workflow_execution().get_by_id(run_id.into()).await {
                Ok(_) => return Ok(()),
                Err(ValidationError::Database(diesel::result::Error::NotFound)) => {}
                Err(e) => return Err(e),
            }
            self.scheduler
                .schedule_workflow_execution_as(
                    run_id.into(),
                    workflow_name,
                    context.clone_data(),
                    priority,
                    cursor.clone(),
                    true,
                )
                .await
                .map(|_| ())
        })
        .await
        .map_err(|e| match e {
            ValidationError::WorkflowNotFound(workflow_name) => {
                WorkflowExecutionError::WorkflowNotFound { workflow_name }
            }
            e => WorkflowExecutionError::Validation(e),
        })?;
        Ok(WorkflowExecution::new(
            run_id,
            workflow_name.to_string(),
            self.clone(),
        ))
    }

    /// Executes a workflow as the execution `run_id`, and waits for its end. It
    /// starts nothing when that execution is there already (CLOACINA-T-1765).
    async fn execute_as(
        &self,
        run_id: Uuid,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        priority: crate::execution_planner::RunPriority,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
        let execution = self
            .execute_async_as(run_id, workflow_name, context, priority, None)
            .await?;
        self.wait_for_end(execution.execution_id).await
    }

    /// Executes a workflow with status callbacks
    ///
    /// # Arguments
    /// * `workflow_name` - Name of the workflow to execute
    /// * `context` - Initial context for the workflow
    /// * `callback` - Callback for receiving status updates
    ///
    /// # Returns
    /// * `Result<WorkflowExecutionResult, WorkflowExecutionError>` - The execution result or an error
    ///
    /// This method blocks until completion, but it sends status updates
    /// through the callback interface.
    async fn execute_with_callback(
        &self,
        workflow_name: &str,
        context: Context<serde_json::Value>,
        callback: Box<dyn crate::executor::workflow_executor::StatusCallback>,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
        // Start async execution
        let execution = self.execute_async(workflow_name, context).await?;
        let execution_id = execution.execution_id;

        // Poll for status changes and call callback
        let mut last_status = WorkflowStatus::Pending;
        callback.on_status_change(last_status.clone());

        loop {
            let current_status = self.get_execution_status(execution_id).await?;

            if current_status != last_status {
                callback.on_status_change(current_status.clone());
                last_status = current_status.clone();
            }

            if current_status.is_terminal() {
                return self.get_execution_result(execution_id).await;
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Gets the current status of a workflow execution
    ///
    /// # Arguments
    /// * `execution_id` - UUID of the workflow execution
    ///
    /// # Returns
    /// * `Result<WorkflowStatus, WorkflowExecutionError>` - The current status or an error
    async fn get_execution_status(
        &self,
        execution_id: Uuid,
    ) -> Result<WorkflowStatus, WorkflowExecutionError> {
        let dal = DAL::new(self.database.clone());
        // Retried on transient DB contention — this read backs every
        // wait_for_completion poll loop (COLLIERY-I-0139).
        let execution = retry_transient(5, Duration::from_millis(100), || async {
            dal.workflow_execution()
                .get_by_id(UniversalUuid(execution_id))
                .await
        })
        .await
        .map_err(|e| WorkflowExecutionError::ExecutionFailed {
            message: format!("Failed to get execution status: {}", e),
        })?;

        // Fallible parse (COR-18). Unknown strings surface as typed
        // error rather than silently coercing to Failed.
        let status = WorkflowStatus::parse_status(execution.status.as_str()).map_err(|s| {
            WorkflowExecutionError::ExecutionFailed {
                message: format!("unknown workflow status in DB: {:?}", s),
            }
        })?;

        Ok(status)
    }

    /// Gets the complete result of a workflow execution
    ///
    /// # Arguments
    /// * `execution_id` - UUID of the workflow execution
    ///
    /// # Returns
    /// * `Result<WorkflowExecutionResult, WorkflowExecutionError>` - The complete result or an error
    async fn get_execution_result(
        &self,
        execution_id: Uuid,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
        self.build_workflow_result(execution_id).await
    }

    /// Cancels a workflow execution that has not ended
    ///
    /// # Arguments
    /// * `execution_id` - UUID of the workflow execution to cancel
    ///
    /// # Returns
    /// * `Result<(), WorkflowExecutionError>` - Success, or an error that
    ///   names the status of an execution that has ended
    async fn cancel_execution(&self, execution_id: Uuid) -> Result<(), WorkflowExecutionError> {
        let dal = DAL::new(self.database.clone());

        let outcome = dal
            .workflow_execution()
            .cancel_run(execution_id.into())
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to cancel execution: {}", e),
            })?;

        let message = match outcome {
            Some(outcome) if outcome.cancelled => return Ok(()),
            Some(outcome) => format!(
                "Cannot cancel workflow with status '{}'. It has already ended.",
                outcome.previous_status
            ),
            None => format!("Failed to cancel execution: no execution has the id {execution_id}"),
        };
        Err(WorkflowExecutionError::ExecutionFailed { message })
    }

    /// Pauses a live workflow execution
    ///
    /// While the execution pauses, the scheduler schedules no new tasks.
    /// Tasks in flight complete normally. You can resume the workflow later.
    ///
    /// # Arguments
    /// * `execution_id` - UUID of the workflow execution to pause
    /// * `reason` - Optional reason for pausing the execution
    ///
    /// # Returns
    /// * `Result<(), WorkflowExecutionError>` - Success or error status
    async fn pause_execution(
        &self,
        execution_id: Uuid,
        reason: Option<&str>,
    ) -> Result<(), WorkflowExecutionError> {
        DAL::new(self.database.clone())
            .workflow_execution()
            .pause(execution_id.into(), reason)
            .await
            .map_err(|e| refusal_or("Failed to pause execution", e))
    }

    /// Resumes a paused workflow execution
    ///
    /// The scheduler schedules tasks for this workflow again on the next
    /// poll cycle.
    ///
    /// # Arguments
    /// * `execution_id` - UUID of the workflow execution to resume
    ///
    /// # Returns
    /// * `Result<(), WorkflowExecutionError>` - Success or error status
    async fn resume_execution(&self, execution_id: Uuid) -> Result<(), WorkflowExecutionError> {
        DAL::new(self.database.clone())
            .workflow_execution()
            .resume(execution_id.into())
            .await
            .map_err(|e| refusal_or("Failed to resume execution", e))
    }

    /// Lists recent workflow executions
    ///
    /// # Returns
    /// * `Result<Vec<WorkflowExecutionResult>, WorkflowExecutionError>` - List of recent executions or an error
    ///
    /// The list has at most the 100 most recent executions.
    async fn list_executions(
        &self,
    ) -> Result<Vec<WorkflowExecutionResult>, WorkflowExecutionError> {
        let dal = DAL::new(self.database.clone());

        let executions = dal
            .workflow_execution()
            .list_recent(100)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to list executions: {}", e),
            })?;

        let mut results = Vec::new();
        for execution in executions {
            if let Ok(result) = self.build_workflow_result(execution.id.into()).await {
                results.push(result);
            }
        }

        Ok(results)
    }

    /// Shuts down the runner
    ///
    /// # Returns
    /// * `Result<(), WorkflowExecutionError>` - Success or error status
    async fn shutdown(&self) -> Result<(), WorkflowExecutionError> {
        DefaultRunner::shutdown(self).await
    }
}
