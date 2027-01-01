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
//! Each state transition that writes an execution event is transactional. The
//! status update and the execution event commit together, or neither commits.

use super::claiming::{no_claim, release_stale_claim, stale_cutoff};
use super::{StaleClaim, TaskExecutionDAL};
use crate::dal::unified::models::{
    NewUnifiedDbContext, NewUnifiedExecutionEvent, TaskAttemptError, UnifiedTaskExecution,
};
use crate::dal::unified::task_execution_metadata::{new_row, upsert_row};
use crate::database::schema::unified::{
    contexts, execution_events, task_attempt_errors, task_executions,
};
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::error::ValidationError;
use crate::models::execution_event::ExecutionEventType;
use crate::models::task_execution_metadata::NewTaskExecutionMetadata;
use diesel::prelude::*;

/// The statuses of a task that has ended. No later write moves a task out of
/// them (CLOACINA-T-1166, CLOACINA-T-1704).
pub(crate) const ENDED_TASK_STATUSES: [&str; 4] = ["Completed", "Failed", "Skipped", "Cancelled"];

/// The statuses in which a runner can hold a task: the recovery of a stale
/// claim writes over these only (CLOACINA-T-1704).
pub(super) const CLAIMABLE_TASK_STATUSES: [&str; 2] = ["Ready", "Running"];

/// What must be true for the abandon of a task that has not ended.
enum AbandonIf {
    /// No other condition.
    NotEnded,
    /// The claim is still stale. The abandon releases it.
    Stale(StaleClaim),
    /// The task is `Running` with no claim, and its last write is before this
    /// time.
    Unclaimed(UniversalTimestamp),
}

/// `task_configuration` with `value` under `name`. A text that is no JSON object
/// stays as it is.
fn with_record(task_configuration: String, name: &str, value: serde_json::Value) -> String {
    match serde_json::from_str(&task_configuration) {
        Ok(serde_json::Value::Object(mut object)) => {
            object.insert(name.to_string(), value);
            serde_json::Value::Object(object).to_string()
        }
        _ => task_configuration,
    }
}

impl<'a> TaskExecutionDAL<'a> {
    /// Marks a task execution as completed.
    ///
    /// This operation is transactional: the status update and the execution
    /// event commit together.
    ///
    /// When `runner_id` is `Some`, a `WHERE claimed_by = runner_id` filter
    /// guards the update. Returns `false` if this runner lost the claim
    /// (another runner owns the task), or if the task has ended. When
    /// `runner_id` is `None`, the update has no claim guard (for callers that
    /// do not claim).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no task execution has this id.
    /// Also returns an error when an update or an insert of the transaction fails.
    pub async fn mark_completed(
        &self,
        task_id: UniversalUuid,
        runner_id: Option<UniversalUuid>,
    ) -> Result<bool, ValidationError> {
        self.complete(task_id, None, None, None, runner_id).await
    }

    /// Marks a task as completed, stores its output context, and links the
    /// two, in one transaction. Thus a runner that lost the claim does not
    /// replace the context of the runner that has it (CLOACINA-T-1723), and
    /// leaves no context row (CLOACINA-T-1788).
    ///
    /// `context` is the row that `output.context_id` names. It is `None` for
    /// an empty context.
    ///
    /// `record` is a name and a value that go into the JSON object of
    /// `task_configuration`. The other names of the object stay.
    ///
    /// The guard and the return value are those of
    /// [`mark_completed`](Self::mark_completed). When the return value is
    /// `false`, the function wrote nothing.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no task execution has this id.
    /// Also returns an error when an update or an insert of the transaction fails.
    pub async fn complete_with_output(
        &self,
        output: NewTaskExecutionMetadata,
        context: Option<NewUnifiedDbContext>,
        record: Option<(&'static str, serde_json::Value)>,
        runner_id: Option<UniversalUuid>,
    ) -> Result<bool, ValidationError> {
        self.complete(
            output.task_execution_id,
            Some(output),
            context,
            record,
            runner_id,
        )
        .await
    }

    async fn complete(
        &self,
        task_id: UniversalUuid,
        output: Option<NewTaskExecutionMetadata>,
        context: Option<NewUnifiedDbContext>,
        record: Option<(&'static str, serde_json::Value)>,
        runner_id: Option<UniversalUuid>,
    ) -> Result<bool, ValidationError> {
        use crate::database::WriteTransaction;

        let output = output.map(new_row);
        let applied = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<bool, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;
                let task_configuration = match record {
                    Some((name, value)) => with_record(task.task_configuration, name, value),
                    None => task.task_configuration,
                };

                // Update task status — guarded by claimed_by when runner_id provided
                let set_clause = (
                    task_executions::status.eq("Completed"),
                    task_executions::completed_at.eq(Some(now)),
                    task_executions::waiting_since.eq(None::<UniversalTimestamp>),
                    task_executions::wait_reason.eq(None::<String>),
                    task_executions::wait_message.eq(None::<String>),
                    task_executions::updated_at.eq(now),
                    task_executions::task_configuration.eq(task_configuration),
                );
                // The result of a task that has ended, for example with a
                // cancelled run (CLOACINA-T-1166), changes nothing.
                let rows = if let Some(rid) = runner_id {
                    diesel::update(
                        task_executions::table
                            .find(task_id)
                            .filter(task_executions::status.ne_all(ENDED_TASK_STATUSES.to_vec()))
                            .filter(task_executions::claimed_by.eq(Some(rid))),
                    )
                    .set(set_clause)
                    .execute(conn)?
                } else {
                    diesel::update(
                        task_executions::table
                            .find(task_id)
                            .filter(task_executions::status.ne_all(ENDED_TASK_STATUSES.to_vec())),
                    )
                    .set(set_clause)
                    .execute(conn)?
                };

                // Only insert event if the update was applied
                if rows > 0 {
                    if let Some(context) = &context {
                        diesel::insert_into(contexts::table)
                            .values(context)
                            .execute(conn)?;
                    }
                    if let Some(output) = &output {
                        upsert_row!(conn, output)?;
                    }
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
    /// This operation is transactional: the status update, the attempt error
    /// row and the execution event commit together.
    ///
    /// When `runner_id` is `Some`, a `WHERE claimed_by = runner_id` filter
    /// guards the update. Returns `false` if this runner lost the claim
    /// (another runner owns the task), or if the task has ended. When
    /// `runner_id` is `None`, the update has no claim guard (for callers that
    /// do not claim).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no task execution has this id.
    /// Also returns an error when an update or an insert of the transaction fails.
    pub async fn mark_failed(
        &self,
        task_id: UniversalUuid,
        error_message: &str,
        runner_id: Option<UniversalUuid>,
    ) -> Result<bool, ValidationError> {
        use crate::database::WriteTransaction;

        // CLOACINA-T-1024: a failure text can carry details (a Python
        // traceback) after a marker. The message goes to `last_error` and the
        // event; the details go to `error_details`.
        let (message, details) = crate::error_details::split_error_details(error_message);
        let error_message = message.to_string();
        let error_details = details.map(crate::error_details::bound_error_details);
        let applied = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<bool, diesel::result::Error, _>(|conn| {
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
                // The failure of a task that has ended, for example with a
                // cancelled run (CLOACINA-T-1166), changes nothing.
                let rows = if let Some(rid) = runner_id {
                    diesel::update(
                        task_executions::table
                            .find(task_id)
                            .filter(task_executions::status.ne_all(ENDED_TASK_STATUSES.to_vec()))
                            .filter(task_executions::claimed_by.eq(Some(rid))),
                    )
                    .set(set_clause)
                    .execute(conn)?
                } else {
                    diesel::update(
                        task_executions::table
                            .find(task_id)
                            .filter(task_executions::status.ne_all(ENDED_TASK_STATUSES.to_vec())),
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
    /// This operation is transactional: the status update and the execution
    /// event commit together, or neither commits.
    ///
    /// The ready-task scan of the push dispatcher (`get_ready_for_retry`) finds
    /// Ready tasks. There is no separate work-distribution queue.
    ///
    /// Sets `waiting_since` to now: the task waits for capacity from here
    /// (CLOACINA-T-1036).
    ///
    /// This changes only a waiting task to Ready (CLOACINA-T-1366). A waiting
    /// task is `NotStarted` or `Pending`, the statuses that the readiness pass
    /// reads. The passes of two replicas can read the same waiting task. When
    /// one pass has already made it Ready, run it and completed it, the write
    /// of the other pass changes nothing. Without the guard, the task goes back
    /// to Ready, a second dispatch claims it and its body runs again. A task of
    /// a cancelled run stays cancelled (CLOACINA-T-1166).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no task execution has this id.
    /// Also returns an error when an update or an insert of the transaction fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn mark_ready(&self, task_id: UniversalUuid) -> Result<(), ValidationError> {
        use crate::database::WriteTransaction;

        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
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
                    task_executions::wait_reason.eq(None::<String>),
                    task_executions::wait_message.eq(None::<String>),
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

    /// Stamps the `started_at` of a task and sets it to `Running` when the
    /// execution of the task begins. A second call changes nothing.
    ///
    /// The executors call this before a task runs, with or without claiming.
    /// `claim_for_runner` does not stamp `started_at`. Without this call,
    /// `started_at` stays NULL and the per-task timeline (the Gantt view) has
    /// no real start offset. The `started_at IS NULL` guard makes the call a
    /// no-op when `started_at` already has a value. A task that has ended does not
    /// start. Best effort: the callers log a failure, and the execution
    /// continues.
    ///
    /// Clears `waiting_since`: the wait for capacity is over
    /// (CLOACINA-T-1036). Clears the wait reason (CLOACINA-T-1148).
    ///
    /// # Errors
    ///
    /// Returns `ValidationError::ConnectionPool` when it cannot get a database connection, or when the update fails.
    pub async fn mark_started(&self, task_id: UniversalUuid) -> Result<(), ValidationError> {
        self.mark_started_by(task_id, None).await
    }

    /// [`mark_started`](Self::mark_started) by the runner that has the claim
    /// (CLOACINA-T-1770). With a `runner`, a task that this runner has no claim
    /// on stays as it is. A `None` is a runner that does not claim.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`mark_started`](Self::mark_started).
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn mark_started_by(
        &self,
        task_id: UniversalUuid,
        runner: Option<UniversalUuid>,
    ) -> Result<(), ValidationError> {
        crate::interact_on_backend!(self.dal, |conn| {
            let now = UniversalTimestamp::now();
            let not_started = task_executions::table
                .find(task_id)
                .filter(task_executions::started_at.is_null())
                .filter(task_executions::status.ne_all(ENDED_TASK_STATUSES.to_vec()));
            let start = (
                task_executions::status.eq("Running"),
                task_executions::started_at.eq(Some(now)),
                task_executions::waiting_since.eq(None::<UniversalTimestamp>),
                task_executions::wait_reason.eq(None::<String>),
                task_executions::wait_message.eq(None::<String>),
                task_executions::updated_at.eq(now),
            );
            match runner {
                Some(_) => {
                    diesel::update(not_started.filter(task_executions::claimed_by.eq(runner)))
                        .set(start)
                        .execute(conn)
                }
                None => diesel::update(not_started).set(start).execute(conn),
            }
        })
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

        Ok(())
    }

    /// Marks a task as skipped with a provided reason.
    ///
    /// This operation is transactional: the status update and the execution
    /// event commit together. A task that has ended stays as it is.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no task execution has this id.
    /// Also returns an error when an update or an insert of the transaction fails.
    pub async fn mark_skipped(
        &self,
        task_id: UniversalUuid,
        reason: &str,
    ) -> Result<(), ValidationError> {
        use crate::database::WriteTransaction;

        let reason = reason.to_string();
        let reason_log = reason.clone();
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;

                // Update task status
                let rows = diesel::update(
                    task_executions::table
                        .find(task_id)
                        .filter(task_executions::status.ne_all(ENDED_TASK_STATUSES.to_vec())),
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
    /// The status becomes `Failed`, and `error_details` starts with
    /// `ABANDONED:`. A task that is not `Ready` or `Running` stays as it is.
    ///
    /// This operation is transactional: the status update and the execution
    /// event commit together.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no task execution has this id.
    /// Also returns an error when an update or an insert of the transaction fails.
    pub async fn mark_abandoned(
        &self,
        task_id: UniversalUuid,
        reason: &str,
    ) -> Result<(), ValidationError> {
        self.abandon(task_id, reason, AbandonIf::NotEnded)
            .await
            .map(|_| ())
    }

    /// [`mark_abandoned`](Self::mark_abandoned) of the task of a stale claim.
    /// The release of the claim and the status update are one transaction
    /// (CLOACINA-T-1710). Returns `false` when the claim is not stale any more
    /// or the task has ended: the call then changes nothing.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`mark_abandoned`](Self::mark_abandoned).
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn abandon_stale_claim(
        &self,
        claim: &StaleClaim,
        reason: &str,
    ) -> Result<bool, ValidationError> {
        self.abandon(claim.task_id, reason, AbandonIf::Stale(claim.clone()))
            .await
    }

    /// [`mark_abandoned`](Self::mark_abandoned) of a task that
    /// [`find_unclaimed_running`](Self::find_unclaimed_running) gave
    /// (CLOACINA-T-1770). Returns `false` and changes nothing when the row
    /// changed since the read.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`mark_abandoned`](Self::mark_abandoned).
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn abandon_unclaimed(
        &self,
        task_id: UniversalUuid,
        reason: &str,
        limit: std::time::Duration,
    ) -> Result<bool, ValidationError> {
        self.abandon(task_id, reason, AbandonIf::Unclaimed(stale_cutoff(limit)))
            .await
    }

    /// Writes the abandon of a task, only when `condition` is true. Returns
    /// whether the call changed the task.
    async fn abandon(
        &self,
        task_id: UniversalUuid,
        reason: &str,
        condition: AbandonIf,
    ) -> Result<bool, ValidationError> {
        use crate::database::WriteTransaction;

        let reason = reason.to_string();
        let applied = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<bool, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();
                // The first write tests the condition and locks the row.
                let holds = match &condition {
                    AbandonIf::NotEnded => 1,
                    AbandonIf::Stale(claim) => release_stale_claim!(conn, claim, now)?,
                    AbandonIf::Unclaimed(cutoff) => diesel::update(
                        task_executions::table
                            .find(task_id)
                            .filter(task_executions::status.eq("Running"))
                            .filter(task_executions::claimed_by.is_null())
                            .filter(task_executions::updated_at.lt(*cutoff)),
                    )
                    .set(task_executions::updated_at.eq(now))
                    .execute(conn)?,
                };
                if holds == 0 {
                    return Ok(false);
                }

                let rows = diesel::update(
                    task_executions::table
                        .find(task_id)
                        .filter(task_executions::status.eq_any(CLAIMABLE_TASK_STATUSES.to_vec())),
                )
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

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;
                if rows == 0 {
                    return Ok(false);
                }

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

                Ok(true)
            })
        })?;

        Ok(applied)
    }

    /// Updates the sub_status of a running task execution.
    ///
    /// Valid values: `Some("Active")`, `Some("Deferred")`, or `None` to clear.
    ///
    /// This operation is transactional. It writes an execution event only when
    /// the task goes into or out of `Deferred`.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no task execution has this id.
    /// Also returns an error when an update or an insert of the transaction fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn set_sub_status(
        &self,
        task_id: UniversalUuid,
        sub_status: Option<&str>,
    ) -> Result<(), ValidationError> {
        use crate::database::WriteTransaction;

        let sub_status_owned = sub_status.map(|s| s.to_string());
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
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
}
