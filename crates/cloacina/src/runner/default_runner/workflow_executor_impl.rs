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
use crate::executor::result_handler::retry_transient;
use crate::executor::workflow_executor::{
    WorkflowExecution, WorkflowExecutionError, WorkflowExecutionResult, WorkflowExecutor,
    WorkflowStatus,
};

use super::DefaultRunner;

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

        // Wait for completion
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
                "Completed" | "Failed" => {
                    return self.build_workflow_result(execution_id).await;
                }
                _ => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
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

    /// Cancels an in-progress workflow execution
    ///
    /// # Arguments
    /// * `execution_id` - UUID of the workflow execution to cancel
    ///
    /// # Returns
    /// * `Result<(), WorkflowExecutionError>` - Success or error status
    async fn cancel_execution(&self, execution_id: Uuid) -> Result<(), WorkflowExecutionError> {
        // Implementation would mark execution as cancelled in database
        // and notify scheduler/executor to stop processing
        let dal = DAL::new(self.database.clone());

        dal.workflow_execution()
            .cancel(execution_id.into())
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to cancel execution: {}", e),
            })?;

        Ok(())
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
        let dal = DAL::new(self.database.clone());

        // Verify the workflow is in a pausable state (Pending or Running)
        let execution = dal
            .workflow_execution()
            .get_by_id(UniversalUuid(execution_id))
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to get execution: {}", e),
            })?;

        // Allow pausing both Pending and Running workflows
        // Pending = waiting to start, Running = actively executing
        if execution.status != "Running" && execution.status != "Pending" {
            return Err(WorkflowExecutionError::ExecutionFailed {
                message: format!(
                    "Cannot pause workflow with status '{}'. Only 'Pending' or 'Running' workflows can be paused.",
                    execution.status
                ),
            });
        }

        dal.workflow_execution()
            .pause(execution_id.into(), reason)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to pause execution: {}", e),
            })?;

        Ok(())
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
        let dal = DAL::new(self.database.clone());

        // Verify the workflow is in a resumable state (Paused)
        let execution = dal
            .workflow_execution()
            .get_by_id(UniversalUuid(execution_id))
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to get execution: {}", e),
            })?;

        if execution.status != "Paused" {
            return Err(WorkflowExecutionError::ExecutionFailed {
                message: format!(
                    "Cannot resume workflow with status '{}'. Only 'Paused' workflows can be resumed.",
                    execution.status
                ),
            });
        }

        dal.workflow_execution()
            .resume(execution_id.into())
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to resume execution: {}", e),
            })?;

        Ok(())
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
