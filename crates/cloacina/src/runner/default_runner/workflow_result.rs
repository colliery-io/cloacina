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

//! Workflow execution results for the DefaultRunner.
//!
//! This module gives the methods that build workflow execution results
//! from database records.

use std::time::Duration;
use uuid::Uuid;

use crate::Context;
use crate::UniversalUuid;
use crate::dal::DAL;
use crate::executor::workflow_executor::{
    TaskResult, WorkflowExecutionError, WorkflowExecutionResult, WorkflowStatus,
};
use crate::task::TaskState;

use super::DefaultRunner;

impl DefaultRunner {
    /// Builds a workflow execution result from an execution ID
    ///
    /// # Arguments
    /// * `execution_id` - UUID of the workflow execution
    ///
    /// # Returns
    /// * `Result<WorkflowExecutionResult, WorkflowExecutionError>` - The complete workflow result or an error
    ///
    /// This method:
    /// 1. Retrieves workflow execution details
    /// 2. Gets all task executions
    /// 3. Retrieves the final context
    /// 4. Builds task results
    /// 5. Constructs the complete workflow execution result
    pub(super) async fn build_workflow_result(
        &self,
        execution_id: Uuid,
    ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
        let dal = DAL::new(self.database.clone());
        workflow_result_from_dal(&dal, execution_id).await
    }
}

/// Builds the result of an execution from its rows: the body of
/// [`DefaultRunner::build_workflow_result`].
async fn workflow_result_from_dal(
    dal: &DAL,
    execution_id: Uuid,
) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
    let workflow_execution = dal
        .workflow_execution()
        .get_by_id(UniversalUuid(execution_id))
        .await
        .map_err(|e| WorkflowExecutionError::ExecutionFailed {
            message: format!("Failed to get workflow execution: {}", e),
        })?;

    let task_executions = dal
        .task_execution()
        .get_all_tasks_for_workflow(UniversalUuid(execution_id))
        .await
        .map_err(|e| WorkflowExecutionError::ExecutionFailed {
            message: format!("Failed to get task executions: {}", e),
        })?;

    // Get final context using DAL
    let final_context = if let Some(context_id) = workflow_execution.context_id {
        dal.context().read(context_id).await.map_err(|e| {
            WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to get context: {}", e),
            }
        })?
    } else {
        Context::new()
    };

    // Build task results
    let task_results: Vec<TaskResult> = task_executions
        .into_iter()
        .map(|task_exec| {
            // CLOACINA-T-1348: `mark_failed` writes the message of a failure to
            // `last_error`, and only a traceback to `error_details`.
            let error_message = if task_exec.status == "Failed" {
                task_exec
                    .last_error
                    .clone()
                    .or_else(|| task_exec.error_details.clone())
            } else {
                task_exec.error_details.clone()
            };
            let status = match task_exec.status.as_str() {
                "Pending" => TaskState::Pending,
                "Running" => TaskState::Running {
                    start_time: task_exec
                        .started_at
                        .map(|ts| ts.0)
                        .unwrap_or_else(chrono::Utc::now),
                },
                "Completed" => TaskState::Completed {
                    completion_time: task_exec
                        .completed_at
                        .map(|ts| ts.0)
                        .unwrap_or_else(chrono::Utc::now),
                },
                "Failed" => TaskState::Failed {
                    error: error_message
                        .clone()
                        .unwrap_or_else(|| "Unknown error".to_string()),
                    failure_time: task_exec
                        .completed_at
                        .map(|ts| ts.0)
                        .unwrap_or_else(chrono::Utc::now),
                },
                "Skipped" => TaskState::Skipped {
                    reason: task_exec
                        .error_details
                        .clone()
                        .unwrap_or_else(|| "Trigger rules not satisfied".to_string()),
                    skip_time: task_exec
                        .completed_at
                        .map(|ts| ts.0)
                        .unwrap_or_else(chrono::Utc::now),
                },
                // CLOACINA-T-1166: a task of a cancelled run.
                "Cancelled" => TaskState::Cancelled {
                    cancel_time: task_exec
                        .completed_at
                        .map(|ts| ts.0)
                        .unwrap_or_else(chrono::Utc::now),
                },
                _ => TaskState::Failed {
                    error: format!("Unknown status: {}", task_exec.status),
                    failure_time: chrono::Utc::now(),
                },
            };

            let duration = task_exec
                .completed_at
                .zip(task_exec.started_at)
                .map(|(end, start)| {
                    let end_utc = end.0;
                    let start_utc = start.0;
                    (end_utc - start_utc).to_std().unwrap_or(Duration::ZERO)
                });

            TaskResult {
                task_name: task_exec.task_name,
                status,
                start_time: task_exec.started_at.map(|ts| ts.0),
                end_time: task_exec.completed_at.map(|ts| ts.0),
                duration,
                attempt_count: task_exec.attempt,
                error_message,
            }
        })
        .collect();

    // Convert status — fallible parse (COR-18). Unknown strings surface
    // as a typed error rather than silently coercing to Failed, which
    // used to mask DB schema drift.
    let status = WorkflowStatus::parse_status(workflow_execution.status.as_str()).map_err(|s| {
        WorkflowExecutionError::ExecutionFailed {
            message: format!("unknown workflow status in DB: {:?}", s),
        }
    })?;

    let duration = workflow_execution.completed_at.map(|end| {
        let end_utc = end.0;
        let start_utc = workflow_execution.started_at.0;
        (end_utc - start_utc).to_std().unwrap_or(Duration::ZERO)
    });

    Ok(WorkflowExecutionResult {
        execution_id,
        workflow_name: workflow_execution.workflow_name,
        status,
        start_time: workflow_execution.started_at.0,
        end_time: workflow_execution.completed_at.map(|ts| ts.0),
        duration,
        final_context,
        task_results,
        error_message: workflow_execution.error_details,
    })
}

/// The embedded result of a cancelled execution (CLOACINA-T-1166).
#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::database::Database;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;

    #[tokio::test]
    async fn a_cancelled_run_reports_its_open_tasks_as_cancelled() {
        let url = format!(
            "file:workflow_result_test_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        let dal = DAL::new(db);
        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "workflow-result-test".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        for (name, status) in [("done", "Completed"), ("waiting", "Ready")] {
            dal.task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run,
                    task_name: format!("t::p::w::{name}"),
                    status: status.into(),
                    attempt: 1,
                    max_attempts: 3,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();
        }

        dal.workflow_execution().cancel(run).await.unwrap();
        let result = workflow_result_from_dal(&dal, run.0).await.unwrap();

        assert_eq!(result.status, WorkflowStatus::Cancelled);
        let state_of = |name: &str| {
            result
                .task_results
                .iter()
                .find(|t| t.task_name == format!("t::p::w::{name}"))
                .unwrap()
                .status
                .clone()
        };
        assert!(state_of("done").is_completed());
        assert!(
            matches!(state_of("waiting"), TaskState::Cancelled { .. }),
            "a cancelled task reads as {:?}",
            state_of("waiting")
        );
    }

    /// CLOACINA-T-1348: the message of a failure goes to `last_error`, and
    /// `error_details` holds only a traceback. A failure with no traceback
    /// (a constructor task) must keep its message in the result.
    #[tokio::test]
    async fn a_failed_task_reports_its_error_message() {
        let url = format!(
            "file:workflow_result_failed_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        let dal = DAL::new(db);
        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "workflow-result-failed".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        let task = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: run,
                task_name: "t::p::w::notify".into(),
                status: "Running".into(),
                attempt: 1,
                max_attempts: 1,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap()
            .id;
        dal.task_execution()
            .mark_failed(task, "slack answered ok: false", None)
            .await
            .unwrap();

        let result = workflow_result_from_dal(&dal, run.0).await.unwrap();
        let notify = &result.task_results[0];
        assert_eq!(
            notify.error_message.as_deref(),
            Some("slack answered ok: false")
        );
        match &notify.status {
            TaskState::Failed { error, .. } => assert_eq!(error, "slack answered ok: false"),
            other => panic!("the task reads as {other:?}"),
        }
    }
}
