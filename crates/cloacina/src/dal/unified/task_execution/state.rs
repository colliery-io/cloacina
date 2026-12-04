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

//! State transition operations for task executions.
//!
//! All state transitions are transactional: the status update and execution event
//! are written atomically. If either fails, both are rolled back.

use super::TaskExecutionDAL;
use crate::dal::unified::models::{
    NewUnifiedExecutionEvent, TaskAttemptError, UnifiedTaskExecution,
};
use crate::database::schema::unified::{execution_events, task_attempt_errors, task_executions};
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::error::ValidationError;
use crate::models::execution_event::ExecutionEventType;
use diesel::prelude::*;

/// The status of a task of a cancelled run (CLOACINA-T-1166). No later write
/// moves a task out of it.
pub(crate) const CANCELLED: &str = "Cancelled";

impl<'a> TaskExecutionDAL<'a> {
    /// Marks a task execution as completed.
    ///
    /// This operation is transactional: the status update and execution event
    /// are written atomically.
    ///
    /// When `runner_id` is `Some`, the update is guarded by a `WHERE claimed_by = runner_id`
    /// filter. Returns `false` if the claim was lost (another runner owns the task).
    /// When `runner_id` is `None`, no claim guard is applied (for non-claiming callers).
    pub async fn mark_completed(
        &self,
        task_id: UniversalUuid,
        runner_id: Option<UniversalUuid>,
    ) -> Result<bool, ValidationError> {
        use diesel::connection::Connection;

        let applied = crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<bool, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;

                // Update task status — guarded by claimed_by when runner_id provided
                let set_clause = (
                    task_executions::status.eq("Completed"),
                    task_executions::completed_at.eq(Some(now)),
                    task_executions::waiting_since.eq(None::<UniversalTimestamp>),
                    task_executions::wait_reason.eq(None::<String>),
                    task_executions::wait_message.eq(None::<String>),
                    task_executions::updated_at.eq(now),
                );
                // CLOACINA-T-1166: the result of a task of a cancelled run
                // changes nothing.
                let rows = if let Some(rid) = runner_id {
                    diesel::update(
                        task_executions::table
                            .find(task_id)
                            .filter(task_executions::status.ne(CANCELLED))
                            .filter(task_executions::claimed_by.eq(Some(rid))),
                    )
                    .set(set_clause)
                    .execute(conn)?
                } else {
                    diesel::update(
                        task_executions::table
                            .find(task_id)
                            .filter(task_executions::status.ne(CANCELLED)),
                    )
                    .set(set_clause)
                    .execute(conn)?
                };

                // Only insert event if the update was applied
                if rows > 0 {
                    let event = NewUnifiedExecutionEvent {
                        id: UniversalUuid::new_v4(),
                        workflow_execution_id: task.workflow_execution_id,
                        task_execution_id: Some(task_id),
                        event_type: ExecutionEventType::TaskCompleted.as_str().to_string(),
                        event_data: None,
                        worker_id: None,
                        created_at: now,
                        request_id: None,
                        runner_id: None,
                        tenant_id: None,
                    };
                    diesel::insert_into(execution_events::table)
                        .values(&event)
                        .execute(conn)?;
                }

                Ok(rows > 0)
            })
        })?;

        Ok(applied)
    }

    /// Marks a task execution as failed with an error message.
    ///
    /// This operation is transactional: the status update and execution event
    /// are written atomically.
    ///
    /// When `runner_id` is `Some`, the update is guarded by a `WHERE claimed_by = runner_id`
    /// filter. Returns `false` if the claim was lost (another runner owns the task).
    /// When `runner_id` is `None`, no claim guard is applied (for non-claiming callers).
    pub async fn mark_failed(
        &self,
        task_id: UniversalUuid,
        error_message: &str,
        runner_id: Option<UniversalUuid>,
    ) -> Result<bool, ValidationError> {
        use diesel::connection::Connection;

        // CLOACINA-T-1024: a failure text can carry details (a Python
        // traceback) after a marker. The message goes to `last_error` and the
        // event; the details go to `error_details`.
        let (message, details) = crate::task_logs::split_error_details(error_message);
        let error_message = message.to_string();
        let error_details = details.map(crate::task_logs::bound_error_details);
        let applied = crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<bool, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;
                // The details of this attempt only (CLOACINA-T-1100).
                let attempt_details = error_details.clone();
                // A failure with no details keeps what the column holds.
                let error_details = error_details.clone().or(task.error_details.clone());

                // Update task status — guarded by claimed_by when runner_id provided
                let set_clause = (
                    task_executions::status.eq("Failed"),
                    task_executions::completed_at.eq(Some(now)),
                    task_executions::last_error.eq(&error_message),
                    task_executions::error_details.eq(&error_details),
                    task_executions::waiting_since.eq(None::<UniversalTimestamp>),
                    task_executions::wait_reason.eq(None::<String>),
                    task_executions::wait_message.eq(None::<String>),
                    task_executions::updated_at.eq(now),
                );
                // CLOACINA-T-1166: the failure of a task of a cancelled run
                // changes nothing.
                let rows = if let Some(rid) = runner_id {
                    diesel::update(
                        task_executions::table
                            .find(task_id)
                            .filter(task_executions::status.ne(CANCELLED))
                            .filter(task_executions::claimed_by.eq(Some(rid))),
                    )
                    .set(set_clause)
                    .execute(conn)?
                } else {
                    diesel::update(
                        task_executions::table
                            .find(task_id)
                            .filter(task_executions::status.ne(CANCELLED)),
                    )
                    .set(set_clause)
                    .execute(conn)?
                };

                // Only insert event if the update was applied
                if rows > 0 {
                    // CLOACINA-T-1100: the error of this attempt, kept with
                    // those of the attempts before it.
                    diesel::insert_into(task_attempt_errors::table)
                        .values(&TaskAttemptError {
                            id: UniversalUuid::new_v4(),
                            task_execution_id: task_id,
                            workflow_execution_id: task.workflow_execution_id,
                            attempt: task.attempt,
                            message: error_message.clone(),
                            details: attempt_details,
                            failed_at: now,
                        })
                        .execute(conn)?;

                    let event_data = serde_json::json!({ "error": error_message }).to_string();
                    let event = NewUnifiedExecutionEvent {
                        id: UniversalUuid::new_v4(),
                        workflow_execution_id: task.workflow_execution_id,
                        task_execution_id: Some(task_id),
                        event_type: ExecutionEventType::TaskFailed.as_str().to_string(),
                        event_data: Some(event_data),
                        worker_id: None,
                        created_at: now,
                        request_id: None,
                        runner_id: None,
                        tenant_id: None,
                    };
                    diesel::insert_into(execution_events::table)
                        .values(&event)
                        .execute(conn)?;
                }

                Ok(rows > 0)
            })
        })?;

        Ok(applied)
    }

    /// Marks a task as ready for execution.
    ///
    /// This operation is transactional: the status update and execution event
    /// are written atomically. If either fails, both are rolled back.
    ///
    /// Ready tasks are picked up by the push dispatcher's ready-task scan
    /// (`get_ready_for_retry`); there is no separate work-distribution queue.
    ///
    /// Sets `waiting_since` to now: the task waits for capacity from here
    /// (CLOACINA-T-1036).
    ///
    /// Only a waiting task (`NotStarted` or `Pending`, the statuses the
    /// readiness pass reads) is made Ready (CLOACINA-T-1366). Two replicas'
    /// passes can read the same waiting task; when one has already made it
    /// Ready, run it and completed it, the other pass's write changes
    /// nothing. Without the guard the task went back to Ready, a second
    /// dispatch claimed it and its body ran again. A task of a cancelled run
    /// stays cancelled (CLOACINA-T-1166).
    pub async fn mark_ready(&self, task_id: UniversalUuid) -> Result<(), ValidationError> {
        use diesel::connection::Connection;

        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;

                let rows = diesel::update(
                    task_executions::table
                        .find(task_id)
                        .filter(task_executions::status.eq_any(["NotStarted", "Pending"])),
                )
                .set((
                    task_executions::status.eq("Ready"),
                    task_executions::waiting_since.eq(Some(now)),
                    task_executions::updated_at.eq(now),
                ))
                .execute(conn)?;
                if rows == 0 {
                    return Ok(());
                }

                // Insert execution event
                let event = NewUnifiedExecutionEvent {
                    id: UniversalUuid::new_v4(),
                    workflow_execution_id: task.workflow_execution_id,
                    task_execution_id: Some(task_id),
                    event_type: ExecutionEventType::TaskMarkedReady.as_str().to_string(),
                    event_data: None,
                    worker_id: None,
                    created_at: now,
                    request_id: None,
                    runner_id: None,
                    tenant_id: None,
                };
                diesel::insert_into(execution_events::table)
                    .values(&event)
                    .execute(conn)?;

                Ok(())
            })
        })?;

        tracing::debug!(task_id = %task_id, "Task marked as Ready");
        Ok(())
    }

    /// Stamps a task's `started_at` (and flips it to `Running`) at the moment
    /// execution begins, idempotently.
    ///
    /// The distributed/claiming path stamps `started_at` via
    /// `claim_for_runner`, but the embedded single-runner
    /// path executes with claiming disabled and never went through a claim — so
    /// `started_at` stayed NULL and the per-task timeline (the Gantt view) had
    /// no real start offset. This is called from the executor before a task
    /// runs; the `started_at IS NULL` guard makes it a no-op when a claim
    /// already stamped it, so the two paths don't fight. Best-effort: failures
    /// are logged by the caller, not fatal to execution.
    ///
    /// Clears `waiting_since`: the wait for capacity is over
    /// (CLOACINA-T-1036). Clears the wait reason (CLOACINA-T-1148).
    pub async fn mark_started(&self, task_id: UniversalUuid) -> Result<(), ValidationError> {
        crate::interact_on_backend!(self.dal, |conn| {
            let now = UniversalTimestamp::now();
            diesel::update(
                task_executions::table
                    .filter(task_executions::id.eq(task_id))
                    .filter(task_executions::started_at.is_null())
                    // CLOACINA-T-1166: a cancelled task does not start.
                    .filter(task_executions::status.ne(CANCELLED)),
            )
            .set((
                task_executions::status.eq("Running"),
                task_executions::started_at.eq(Some(now)),
                task_executions::waiting_since.eq(None::<UniversalTimestamp>),
                task_executions::wait_reason.eq(None::<String>),
                task_executions::wait_message.eq(None::<String>),
                task_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

        Ok(())
    }

    /// Marks a task as skipped with a provided reason.
    ///
    /// This operation is transactional: the status update and execution event
    /// are written atomically.
    pub async fn mark_skipped(
        &self,
        task_id: UniversalUuid,
        reason: &str,
    ) -> Result<(), ValidationError> {
        use diesel::connection::Connection;

        let reason = reason.to_string();
        let reason_log = reason.clone();
        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;

                // Update task status. CLOACINA-T-1166: a task of a cancelled
                // run stays cancelled.
                let rows = diesel::update(
                    task_executions::table
                        .find(task_id)
                        .filter(task_executions::status.ne(CANCELLED)),
                )
                .set((
                    task_executions::status.eq("Skipped"),
                    task_executions::error_details.eq(&reason),
                    task_executions::waiting_since.eq(None::<UniversalTimestamp>),
                    task_executions::wait_reason.eq(None::<String>),
                    task_executions::wait_message.eq(None::<String>),
                    task_executions::updated_at.eq(now),
                ))
                .execute(conn)?;
                if rows == 0 {
                    return Ok(());
                }

                // Insert execution event with skip reason
                let event_data = serde_json::json!({ "reason": reason }).to_string();
                let event = NewUnifiedExecutionEvent {
                    id: UniversalUuid::new_v4(),
                    workflow_execution_id: task.workflow_execution_id,
                    task_execution_id: Some(task_id),
                    event_type: ExecutionEventType::TaskSkipped.as_str().to_string(),
                    event_data: Some(event_data),
                    worker_id: None,
                    created_at: now,
                    request_id: None,
                    runner_id: None,
                    tenant_id: None,
                };
                diesel::insert_into(execution_events::table)
                    .values(&event)
                    .execute(conn)?;

                Ok(())
            })
        })?;

        tracing::info!(task_id = %task_id, reason = %reason_log, "Task marked as Skipped");
        Ok(())
    }

    /// Marks a task as permanently abandoned after too many recovery attempts.
    ///
    /// This operation is transactional: the status update and execution event
    /// are written atomically.
    pub async fn mark_abandoned(
        &self,
        task_id: UniversalUuid,
        reason: &str,
    ) -> Result<(), ValidationError> {
        use diesel::connection::Connection;

        let reason = reason.to_string();
        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;

                // Update task status
                diesel::update(task_executions::table.find(task_id))
                    .set((
                        task_executions::status.eq("Failed"),
                        task_executions::completed_at.eq(Some(now)),
                        task_executions::error_details.eq(format!("ABANDONED: {}", reason)),
                        task_executions::waiting_since.eq(None::<UniversalTimestamp>),
                        task_executions::wait_reason.eq(None::<String>),
                        task_executions::wait_message.eq(None::<String>),
                        task_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;

                // Insert execution event with abandonment reason
                let event_data = serde_json::json!({ "reason": reason }).to_string();
                let event = NewUnifiedExecutionEvent {
                    id: UniversalUuid::new_v4(),
                    workflow_execution_id: task.workflow_execution_id,
                    task_execution_id: Some(task_id),
                    event_type: ExecutionEventType::TaskAbandoned.as_str().to_string(),
                    event_data: Some(event_data),
                    worker_id: None,
                    created_at: now,
                    request_id: None,
                    runner_id: None,
                    tenant_id: None,
                };
                diesel::insert_into(execution_events::table)
                    .values(&event)
                    .execute(conn)?;

                Ok(())
            })
        })?;

        Ok(())
    }

    /// Updates the sub_status of a running task execution.
    ///
    /// Valid values: `Some("Active")`, `Some("Deferred")`, or `None` to clear.
    ///
    /// This operation is transactional when transitioning to/from Deferred state.
    pub async fn set_sub_status(
        &self,
        task_id: UniversalUuid,
        sub_status: Option<&str>,
    ) -> Result<(), ValidationError> {
        use diesel::connection::Connection;

        let sub_status_owned = sub_status.map(|s| s.to_string());
        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Get task info for event (need to check previous sub_status)
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;
                let was_deferred = task.sub_status.as_deref() == Some("Deferred");

                // Update task sub_status
                diesel::update(task_executions::table.find(task_id))
                    .set((
                        task_executions::sub_status.eq(&sub_status_owned),
                        task_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;

                // Emit event only for deferred/resumed transitions
                let event_type = match (was_deferred, sub_status_owned.as_deref()) {
                    (false, Some("Deferred")) => Some(ExecutionEventType::TaskDeferred),
                    (true, Some("Active") | None) => Some(ExecutionEventType::TaskResumed),
                    _ => None,
                };

                if let Some(event_type) = event_type {
                    let event = NewUnifiedExecutionEvent {
                        id: UniversalUuid::new_v4(),
                        workflow_execution_id: task.workflow_execution_id,
                        task_execution_id: Some(task_id),
                        event_type: event_type.as_str().to_string(),
                        event_data: None,
                        worker_id: None,
                        created_at: now,
                        request_id: None,
                        runner_id: None,
                        tenant_id: None,
                    };
                    diesel::insert_into(execution_events::table)
                        .values(&event)
                        .execute(conn)?;
                }

                Ok(())
            })
        })?;

        Ok(())
    }

    /// Resets the retry state for a task to its initial state.
    ///
    /// This operation is transactional: the status update and execution event
    /// are written atomically.
    pub async fn reset_retry_state(&self, task_id: UniversalUuid) -> Result<(), ValidationError> {
        use diesel::connection::Connection;

        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;

                // Reset task state
                diesel::update(task_executions::table.find(task_id))
                    .set((
                        task_executions::attempt.eq(1),
                        task_executions::retry_at.eq(None::<UniversalTimestamp>),
                        task_executions::started_at.eq(None::<UniversalTimestamp>),
                        task_executions::completed_at.eq(None::<UniversalTimestamp>),
                        task_executions::last_error.eq(None::<String>),
                        task_executions::status.eq("Ready"),
                        task_executions::waiting_since.eq(Some(now)),
                        task_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;

                // Insert execution event
                let event = NewUnifiedExecutionEvent {
                    id: UniversalUuid::new_v4(),
                    workflow_execution_id: task.workflow_execution_id,
                    task_execution_id: Some(task_id),
                    event_type: ExecutionEventType::TaskReset.as_str().to_string(),
                    event_data: None,
                    worker_id: None,
                    created_at: now,
                    request_id: None,
                    runner_id: None,
                    tenant_id: None,
                };
                diesel::insert_into(execution_events::table)
                    .values(&event)
                    .execute(conn)?;

                Ok(())
            })
        })?;

        Ok(())
    }
}
