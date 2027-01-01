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

//! The operations that claim tasks and plan their retries.
//!
//! Each write runs in a transaction. A state change and its execution event
//! commit together. If one fails, the transaction rolls back both.

use super::state::ENDED_TASK_STATUSES;
use super::{HeartbeatResult, RunnerClaimResult, StaleClaim, TaskExecutionDAL};
use crate::dal::unified::models::{
    NewUnifiedExecutionEvent, TaskAttemptError, UnifiedTaskExecution,
};
use crate::database::schema::unified::{
    execution_events, task_attempt_errors, task_executions, workflow_executions,
};
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::error::ValidationError;
use crate::models::execution_event::ExecutionEventType;
use crate::models::task_execution::TaskExecution;
use cloacina_api_types::TaskWaitReason;
use diesel::prelude::*;

/// The `wait_reason` and `wait_message` columns for a reason (CLOACINA-T-1148).
fn reason_columns(reason: Option<&TaskWaitReason>) -> (Option<String>, Option<String>) {
    match reason {
        Some(r) => (Some(r.code.clone()), Some(r.message.clone())),
        None => (None, None),
    }
}

/// The columns of a task that no runner holds: no claim, no heartbeat and no
/// fleet dispatch.
macro_rules! no_claim {
    ($now:expr) => {
        (
            task_executions::claimed_by.eq(None::<UniversalUuid>),
            task_executions::heartbeat_at.eq(None::<UniversalTimestamp>),
            task_executions::fleet_agent_id.eq(None::<String>),
            task_executions::fleet_dispatch_id.eq(None::<String>),
            task_executions::fleet_packet_row_id.eq(None::<i64>),
            task_executions::fleet_dispatch_claimed_by.eq(None::<UniversalUuid>),
            task_executions::updated_at.eq($now),
        )
    };
}

/// Releases the stale claim `$claim`, inside the transaction that recovers its
/// task (CLOACINA-T-1710). Gives the number of rows. It is 0 when the task has
/// ended or the claim changed since the read. A change is another runner, or a
/// heartbeat of the same one.
macro_rules! release_stale_claim {
    ($conn:expr, $claim:expr, $now:expr) => {
        diesel::update(
            task_executions::table
                .find($claim.task_id)
                .filter(task_executions::claimed_by.eq(Some($claim.claimed_by)))
                .filter(
                    task_executions::heartbeat_at.le(Some(UniversalTimestamp($claim.heartbeat_at))),
                )
                .filter(task_executions::status.eq_any(
                    $crate::dal::unified::task_execution::state::CLAIMABLE_TASK_STATUSES.to_vec(),
                )),
        )
        .set(no_claim!($now))
        .execute($conn)
    };
}
pub(super) use {no_claim, release_stale_claim};

/// Whether a put-off keeps the current reason of the row (CLOACINA-T-1167).
/// It keeps it when two conditions are true. The row has a code that the
/// autoscaler wrote: a max held back a scale-up. The reason of the put-off is
/// one that the max explains (`no_capacity`, `no_agent`). A put-off with
/// another reason, or with none, writes its own.
fn keeps_held_back_reason(current: Option<&str>, new: Option<&TaskWaitReason>) -> bool {
    match (current, new) {
        (Some(current), Some(new)) => {
            TaskWaitReason::HELD_BACK.contains(&current)
                && TaskWaitReason::EXPLAINED_BY_A_MAX.contains(&new.code.as_str())
        }
        _ => false,
    }
}

/// The ids of the cancelled runs, as a subquery (CLOACINA-T-1166): the
/// dispatcher's reads leave out their tasks.
fn cancelled_runs() -> diesel::dsl::Select<
    diesel::dsl::Filter<
        workflow_executions::table,
        diesel::dsl::Eq<workflow_executions::status, &'static str>,
    >,
    workflow_executions::id,
> {
    workflow_executions::table
        .filter(workflow_executions::status.eq("Cancelled"))
        .select(workflow_executions::id)
}

/// The heartbeat time before which a claim is stale.
pub(super) fn stale_cutoff(threshold: std::time::Duration) -> UniversalTimestamp {
    UniversalTimestamp(
        chrono::Utc::now()
            - chrono::Duration::from_std(threshold).unwrap_or(chrono::Duration::seconds(60)),
    )
}

/// Whether the row is in a fleet dispatch that its claim recorded
/// (CLOACINA-T-1136): `fleet_dispatch_id` has a value and
/// `fleet_dispatch_claimed_by` is the runner of the claim. Only then is the
/// dispatch that it names the live dispatch of its claim.
///
/// A runner of the previous release claims and sends a task without knowing
/// the dispatch columns; it neither writes nor clears them. Its row can still
/// name an older dispatch, recorded under another claim or under none.
fn in_recorded_fleet_dispatch(task: &UnifiedTaskExecution) -> bool {
    task.fleet_dispatch_id.is_some()
        && task.claimed_by.is_some()
        && task.fleet_dispatch_claimed_by == task.claimed_by
}

impl<'a> TaskExecutionDAL<'a> {
    /// Updates the retry schedule of a task with a new attempt count and retry
    /// time. The task goes back to `Ready`. A task that has ended, for example
    /// with a cancelled execution, gets no retry: the call changes nothing.
    ///
    /// The status update and the execution event commit in one transaction.
    ///
    /// Sets `waiting_since` to `retry_at` (CLOACINA-T-1036): the backoff is
    /// not a wait for capacity, so the wait starts when the retry is due.
    /// Until then the value is in the future, and the waiting count does not
    /// include the task.
    ///
    /// Clears `artifact_fetch_wait_since` (CLOACINA-T-1064): the wait for the
    /// package artifact has its limit per attempt, and this starts a new one.
    ///
    /// `error` is the failure text of the failed attempt (CLOACINA-T-1100).
    /// When it has a value, a row of `task_attempt_errors` keeps it for that
    /// attempt (`new_attempt - 1`), in the same transaction.
    ///
    /// This call does not look at the claim of the task: it is for callers
    /// that do not claim.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no task execution has this id.
    /// Also returns an error when an insert or the update of the transaction fails.
    pub async fn schedule_retry(
        &self,
        task_id: UniversalUuid,
        retry_at: UniversalTimestamp,
        new_attempt: i32,
        error: Option<&str>,
    ) -> Result<(), ValidationError> {
        self.schedule_retry_by(task_id, retry_at, new_attempt, error, None)
            .await
            .map(|_| ())
    }

    /// [`schedule_retry`](Self::schedule_retry) by the runner `runner_id`
    /// (CLOACINA-T-1710). When `runner_id` is `Some`, only the runner that
    /// holds the claim gets the retry, as for `mark_completed` and
    /// `mark_failed`. Returns `false` when the call changed nothing: this
    /// runner lost the claim, or the task has ended.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`schedule_retry`](Self::schedule_retry).
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn schedule_retry_by(
        &self,
        task_id: UniversalUuid,
        retry_at: UniversalTimestamp,
        new_attempt: i32,
        error: Option<&str>,
        runner_id: Option<UniversalUuid>,
    ) -> Result<bool, ValidationError> {
        use crate::database::WriteTransaction;

        let error = error.map(str::to_string);
        let applied = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<bool, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                let set_clause = (
                    task_executions::status.eq("Ready"),
                    task_executions::attempt.eq(new_attempt),
                    task_executions::retry_at.eq(Some(retry_at)),
                    task_executions::waiting_since.eq(Some(retry_at)),
                    task_executions::artifact_fetch_wait_since.eq(None::<UniversalTimestamp>),
                    task_executions::started_at.eq(None::<UniversalTimestamp>),
                    task_executions::completed_at.eq(None::<UniversalTimestamp>),
                    task_executions::updated_at.eq(now),
                );
                let not_ended = task_executions::table
                    .find(task_id)
                    .filter(task_executions::status.ne_all(ENDED_TASK_STATUSES.to_vec()));
                let rows = if let Some(rid) = runner_id {
                    diesel::update(not_ended.filter(task_executions::claimed_by.eq(Some(rid))))
                        .set(set_clause)
                        .execute(conn)?
                } else {
                    diesel::update(not_ended).set(set_clause).execute(conn)?
                };

                // Get task info for event
                let task: UnifiedTaskExecution =
                    task_executions::table.find(task_id).first(conn)?;
                if rows == 0 {
                    return Ok(false);
                }

                if let Some(text) = &error {
                    diesel::insert_into(task_attempt_errors::table)
                        .values(&TaskAttemptError::new(
                            task_id,
                            task.workflow_execution_id,
                            new_attempt - 1,
                            text,
                            now,
                        ))
                        .execute(conn)?;
                }

                // Insert execution event with retry details
                let mut event_data = serde_json::json!({
                    "attempt": new_attempt,
                    "retry_at": retry_at.to_string()
                });
                // CLOACINA-T-1613: the message of the failed attempt, as the
                // `task_failed` event of the last attempt has it.
                if let Some(text) = &error {
                    event_data["error"] = crate::error_details::error_message(text).into();
                }
                let event_data = event_data.to_string();
                let event = NewUnifiedExecutionEvent {
                    id: UniversalUuid::new_v4(),
                    workflow_execution_id: task.workflow_execution_id,
                    task_execution_id: Some(task_id),
                    event_type: ExecutionEventType::TaskRetryScheduled.as_str().to_string(),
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

    /// Put a task back in the queue until `not_before`, with no change to its
    /// attempt count (CLOACINA-T-1012).
    ///
    /// Use it when a dispatch cannot start, and the cause is not a failure of
    /// the task. Either no agent of its tenant has a free slot, or the target
    /// agent was full. [`schedule_retry`](Self::schedule_retry) uses up an
    /// attempt; this function does not. Thus a task can wait for capacity for
    /// as long as necessary. The caller releases its claim after this call.
    /// Writes no execution event: a waiting task would write one every few
    /// seconds.
    ///
    /// The function does not write `waiting_since` (CLOACINA-T-1036). The task
    /// has waited for capacity since it became `Ready`, and each deferral moves
    /// only `retry_at`. So the task stays in
    /// [`waiting_task_stats`](Self::waiting_task_stats) between tries and its
    /// age keeps growing.
    ///
    /// The function changes only a `Ready` task. Returns `false` when the task
    /// is in another state.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn defer_dispatch(
        &self,
        task_id: UniversalUuid,
        not_before: UniversalTimestamp,
    ) -> Result<bool, ValidationError> {
        self.defer_dispatch_because(task_id, not_before, None).await
    }

    /// [`defer_dispatch`](Self::defer_dispatch), and the row records why the
    /// task waits (CLOACINA-T-1148). The reason rides in the same write, so a
    /// put-off costs no extra write. `None` clears it.
    ///
    /// A `no_capacity` or `no_agent` put-off keeps a `pool_at_max` or
    /// `tenant_agent_limit` the autoscaler wrote (CLOACINA-T-1167): the max
    /// is why there is no room.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn defer_dispatch_because(
        &self,
        task_id: UniversalUuid,
        not_before: UniversalTimestamp,
        reason: Option<&TaskWaitReason>,
    ) -> Result<bool, ValidationError> {
        use crate::database::WriteTransaction;

        let now = UniversalTimestamp::now();
        let reason = reason.cloned();
        let rows: usize = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<usize, diesel::result::Error, _>(|conn| {
                let current: Option<Option<String>> = task_executions::table
                    .find(task_id)
                    .select(task_executions::wait_reason)
                    .first(conn)
                    .optional()?;
                let target = task_executions::table
                    .find(task_id)
                    .filter(task_executions::status.eq("Ready"));
                if keeps_held_back_reason(current.flatten().as_deref(), reason.as_ref()) {
                    return diesel::update(target)
                        .set((
                            task_executions::retry_at.eq(Some(not_before)),
                            task_executions::started_at.eq(None::<UniversalTimestamp>),
                            task_executions::updated_at.eq(now),
                        ))
                        .execute(conn);
                }
                let (code, message) = reason_columns(reason.as_ref());
                diesel::update(target)
                    .set((
                        task_executions::retry_at.eq(Some(not_before)),
                        task_executions::started_at.eq(None::<UniversalTimestamp>),
                        task_executions::wait_reason.eq(code),
                        task_executions::wait_message.eq(message),
                        task_executions::updated_at.eq(now),
                    ))
                    .execute(conn)
            })
        })?;
        Ok(rows > 0)
    }

    /// Undo the start of a dispatch and put the task back in the queue until
    /// `not_before`, with no change to its attempt count (CLOACINA-T-1043).
    ///
    /// For the fleet: the executor stamps the start
    /// ([`mark_started`](Self::mark_started): `Running`, `started_at`, no
    /// `waiting_since`) when it gives the packet to an agent. When that agent
    /// then refuses the packet as full, the task did not run.
    /// [`defer_dispatch`](Self::defer_dispatch) changes only a `Ready` task,
    /// so it cannot take this case. The task would stay `Running`, and after
    /// the caller releases its claim, nothing would pick it up.
    ///
    /// The task goes back to `Ready` with no start time. The function writes
    /// `waiting_since` again. It uses the value that the row still has, else
    /// `waiting_since` (the value that the caller read before the start), else
    /// now. So a refusal does not reset how long the task has waited, and the
    /// task is in [`waiting_task_stats`](Self::waiting_task_stats) again.
    /// Writes no execution event, like `defer_dispatch`.
    ///
    /// The function changes only a `Running` or `Ready` task whose claim
    /// `runner_id` holds (CLOACINA-A-0017: state changes only under the claim).
    /// Returns `false` for any other task. The caller releases its claim after
    /// this call.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn defer_dispatch_after_start(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
        not_before: UniversalTimestamp,
        waiting_since: Option<UniversalTimestamp>,
    ) -> Result<bool, ValidationError> {
        self.defer_started_dispatch(task_id, runner_id, not_before, waiting_since, None, None)
            .await
    }

    /// [`defer_dispatch_after_start`](Self::defer_dispatch_after_start), and
    /// the row records why the task waits (CLOACINA-T-1148), in the same
    /// write.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn defer_dispatch_after_start_because(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
        not_before: UniversalTimestamp,
        waiting_since: Option<UniversalTimestamp>,
        reason: &TaskWaitReason,
    ) -> Result<bool, ValidationError> {
        self.defer_started_dispatch(
            task_id,
            runner_id,
            not_before,
            waiting_since,
            None,
            Some(reason),
        )
        .await
    }

    /// [`defer_dispatch_after_start`](Self::defer_dispatch_after_start) for a
    /// dispatch that the agent refused because it could not fetch the package
    /// artifact (CLOACINA-T-1064).
    ///
    /// It makes the same write. It also records from when the task waits for
    /// its artifact: `artifact_fetch_wait_since` keeps the value of the row,
    /// else it gets `fetch_wait_since`. So the first such refusal of an
    /// attempt stamps the time, and the later ones keep it, on every server
    /// replica. The caller reads the column before the dispatch and stops
    /// the wait at its limit. [`schedule_retry`](Self::schedule_retry) clears
    /// it for the next attempt.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn defer_dispatch_after_fetch_refusal(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
        not_before: UniversalTimestamp,
        waiting_since: Option<UniversalTimestamp>,
        fetch_wait_since: UniversalTimestamp,
    ) -> Result<bool, ValidationError> {
        self.defer_dispatch_after_fetch_refusal_because(
            task_id,
            runner_id,
            not_before,
            waiting_since,
            fetch_wait_since,
            None,
        )
        .await
    }

    /// [`defer_dispatch_after_fetch_refusal`](Self::defer_dispatch_after_fetch_refusal),
    /// and the row records why the task waits (CLOACINA-T-1148), in the same
    /// write. `None` clears it.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn defer_dispatch_after_fetch_refusal_because(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
        not_before: UniversalTimestamp,
        waiting_since: Option<UniversalTimestamp>,
        fetch_wait_since: UniversalTimestamp,
        reason: Option<&TaskWaitReason>,
    ) -> Result<bool, ValidationError> {
        self.defer_started_dispatch(
            task_id,
            runner_id,
            not_before,
            waiting_since,
            Some(fetch_wait_since),
            reason,
        )
        .await
    }

    async fn defer_started_dispatch(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
        not_before: UniversalTimestamp,
        waiting_since: Option<UniversalTimestamp>,
        fetch_wait_since: Option<UniversalTimestamp>,
        reason: Option<&TaskWaitReason>,
    ) -> Result<bool, ValidationError> {
        use crate::database::WriteTransaction;

        let reason = reason.cloned();
        let rows: usize = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<usize, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();
                type Kept = (
                    Option<UniversalTimestamp>,
                    Option<UniversalTimestamp>,
                    Option<String>,
                    Option<String>,
                );
                let kept: Option<Kept> = task_executions::table
                    .find(task_id)
                    .select((
                        task_executions::waiting_since,
                        task_executions::artifact_fetch_wait_since,
                        task_executions::wait_reason,
                        task_executions::wait_message,
                    ))
                    .first(conn)
                    .optional()?;
                let Some((kept, kept_fetch_wait, kept_code, kept_message)) = kept else {
                    return Ok(0);
                };
                // CLOACINA-T-1167: a held-back code stays over a reason the
                // max explains.
                let (code, message) =
                    if keeps_held_back_reason(kept_code.as_deref(), reason.as_ref()) {
                        (kept_code, kept_message)
                    } else {
                        reason_columns(reason.as_ref())
                    };
                let waiting_since = kept.or(waiting_since).unwrap_or(now);
                let fetch_wait_since = kept_fetch_wait.or(fetch_wait_since);
                diesel::update(
                    task_executions::table
                        .find(task_id)
                        .filter(task_executions::claimed_by.eq(Some(runner_id)))
                        .filter(task_executions::status.eq_any(vec!["Running", "Ready"])),
                )
                .set((
                    task_executions::status.eq("Ready"),
                    task_executions::retry_at.eq(Some(not_before)),
                    task_executions::started_at.eq(None::<UniversalTimestamp>),
                    task_executions::waiting_since.eq(Some(waiting_since)),
                    task_executions::artifact_fetch_wait_since.eq(fetch_wait_since),
                    task_executions::wait_reason.eq(code),
                    task_executions::wait_message.eq(message),
                    task_executions::updated_at.eq(now),
                ))
                .execute(conn)
            })
        })?;
        Ok(rows > 0)
    }

    // ========================================================================
    // Runner-level claiming (for horizontal scaling)
    // ========================================================================

    /// Atomically claim a task for a specific runner.
    ///
    /// Only succeeds if `claimed_by` is currently NULL and the task is
    /// `Ready`. Sets `claimed_by` to the UUID of the runner and `heartbeat_at`
    /// to now.
    ///
    /// CLOACINA-T-1350: the scheduler reads Ready tasks without a lock. A
    /// dispatch can reach its claim after another runner claimed, ran and
    /// completed the task, and released the claim. The function claims only a
    /// Ready task, so that late dispatch does not run the task again.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn claim_for_runner(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
    ) -> Result<RunnerClaimResult, ValidationError> {
        let now = UniversalTimestamp::now();
        let rows_updated: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .find(task_id)
                    .filter(task_executions::claimed_by.is_null())
                    // A task of a cancelled run (CLOACINA-T-1166) or a task
                    // that has ended is not Ready: it is not run.
                    .filter(task_executions::status.eq("Ready")),
            )
            .set((
                task_executions::claimed_by.eq(Some(runner_id)),
                task_executions::heartbeat_at.eq(Some(now)),
                task_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;

        Ok(if rows_updated > 0 {
            RunnerClaimResult::Claimed
        } else {
            RunnerClaimResult::AlreadyClaimed
        })
    }

    /// Update heartbeat for a claimed task.
    ///
    /// Only succeeds if `claimed_by` matches the given `runner_id`.
    /// Returns `ClaimLost` if another runner has taken over.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn heartbeat(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
    ) -> Result<HeartbeatResult, ValidationError> {
        let now = UniversalTimestamp::now();
        let rows_updated: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .find(task_id)
                    .filter(task_executions::claimed_by.eq(Some(runner_id))),
            )
            .set((
                task_executions::heartbeat_at.eq(Some(now)),
                task_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;

        Ok(if rows_updated > 0 {
            HeartbeatResult::Ok
        } else {
            HeartbeatResult::ClaimLost
        })
    }

    /// Release the claim of a runner on a task (on completion or failure).
    ///
    /// A `Running` task keeps its claim (CLOACINA-T-1770): the write of its end
    /// failed. The heartbeat has stopped, so the claim gets stale, and the
    /// stale claim sweeper recovers the task. Nothing recovers it with no claim.
    ///
    /// Clears `claimed_by` and `heartbeat_at`, and `fleet_agent_id`
    /// (CLOACINA-T-1027): a task with no dispatch is on no agent. It also
    /// clears the fleet dispatch (`fleet_dispatch_id`, `fleet_packet_row_id`,
    /// CLOACINA-T-1084, `fleet_dispatch_claimed_by`, CLOACINA-T-1136): a
    /// dispatch lasts as long as its claim.
    ///
    /// The function releases only the claim of `runner_id` (CLOACINA-T-1349).
    /// A takeover or a sweep can move the claim to another runner. Then the
    /// first runner leaves the new claim and its dispatch as they are.
    /// Returns `true` when this call released the claim.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn release_runner_claim(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
    ) -> Result<bool, ValidationError> {
        let now = UniversalTimestamp::now();
        let rows: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .find(task_id)
                    .filter(task_executions::claimed_by.eq(Some(runner_id)))
                    .filter(task_executions::status.ne("Running")),
            )
            .set(no_claim!(now))
            .execute(conn)
        })?;

        Ok(rows > 0)
    }

    /// Stamp the start of a fleet dispatch and record the dispatch
    /// (CLOACINA-T-1084), in one write. The write holds what
    /// [`mark_started`](Self::mark_started) writes (`Running`, `started_at`,
    /// no `waiting_since`, no wait reason). It adds the `dispatch_id` of the
    /// work packet and the `delivery_outbox` row of the packet. It also adds
    /// the runner of the claim (`fleet_dispatch_claimed_by`, CLOACINA-T-1136).
    ///
    /// The fleet executor that holds the claim writes it when it gives the
    /// packet to an agent. The release of the claim clears the dispatch
    /// ([`release_runner_claim`](Self::release_runner_claim)). With these
    /// columns, another server replica can take over the wait of the
    /// dispatch when the sender replica stops
    /// ([`find_stale_fleet_dispatches`](Self::find_stale_fleet_dispatches)).
    ///
    /// The function changes only a row whose claim `runner_id` holds, of a
    /// task that has not ended. Returns `false` for any other row.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn mark_started_in_fleet_dispatch(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
        dispatch_id: &str,
        packet_row_id: i64,
    ) -> Result<bool, ValidationError> {
        let now = UniversalTimestamp::now();
        let dispatch_id = dispatch_id.to_string();
        let rows: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .find(task_id)
                    .filter(task_executions::claimed_by.eq(Some(runner_id)))
                    .filter(task_executions::status.ne_all(ENDED_TASK_STATUSES.to_vec())),
            )
            .set((
                task_executions::status.eq("Running"),
                task_executions::started_at.eq(Some(now)),
                task_executions::waiting_since.eq(None::<UniversalTimestamp>),
                task_executions::wait_reason.eq(None::<String>),
                task_executions::wait_message.eq(None::<String>),
                task_executions::fleet_dispatch_id.eq(Some(dispatch_id)),
                task_executions::fleet_packet_row_id.eq(Some(packet_row_id)),
                task_executions::fleet_dispatch_claimed_by.eq(Some(runner_id)),
                task_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(rows > 0)
    }

    /// The fleet dispatches whose executor stopped (CLOACINA-T-1084). Each row
    /// is `Running` or `Ready`, and its heartbeat is older than `threshold`.
    /// Its claim recorded its fleet dispatch (see `in_recorded_fleet_dispatch`).
    ///
    /// A runner of the previous release does not write the dispatch columns.
    /// A row with old columns from such a runner is not in the result
    /// (CLOACINA-T-1136): the dispatch it names is not that of its claim. The
    /// stale claim sweeper recovers it as any stale claim.
    ///
    /// The fleet executor reads these rows. It takes over the wait of a
    /// dispatch that is still in flight on an agent
    /// ([`take_over_stale_claim`](Self::take_over_stale_claim)). Or it gives a
    /// lost dispatch back to the stale claim sweeper
    /// ([`hand_back_lost_fleet_dispatch`](Self::hand_back_lost_fleet_dispatch)).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn find_stale_fleet_dispatches(
        &self,
        threshold: std::time::Duration,
    ) -> Result<Vec<TaskExecution>, ValidationError> {
        let cutoff = stale_cutoff(threshold);
        let stale: Vec<UnifiedTaskExecution> = crate::interact_on_backend!(self.dal, |conn| {
            task_executions::table
                .filter(task_executions::claimed_by.is_not_null())
                .filter(task_executions::heartbeat_at.lt(Some(cutoff)))
                .filter(task_executions::fleet_dispatch_id.is_not_null())
                .filter(task_executions::status.eq_any(vec!["Running", "Ready"]))
                .load(conn)
        })?;
        Ok(stale
            .into_iter()
            .filter(in_recorded_fleet_dispatch)
            .map(Into::into)
            .collect())
    }

    /// Move a stale claim to `new_runner` (CLOACINA-T-1084). The task must be
    /// `Running` or `Ready`. `old_runner` must still hold the claim, with a
    /// heartbeat older than `threshold`. The claim of `old_runner` must have
    /// recorded the fleet dispatch (CLOACINA-T-1136).
    ///
    /// The move sets the heartbeat to now. It keeps the fleet dispatch columns
    /// and records the dispatch under the new claim, so the dispatch goes on.
    ///
    /// The compare and set is the guard between replicas: of two that try,
    /// one moves the claim. A runner that heartbeats again in the meantime
    /// keeps its claim. Returns `true` when this call moved it.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn take_over_stale_claim(
        &self,
        task_id: UniversalUuid,
        old_runner: UniversalUuid,
        new_runner: UniversalUuid,
        threshold: std::time::Duration,
    ) -> Result<bool, ValidationError> {
        let cutoff = stale_cutoff(threshold);
        let now = UniversalTimestamp::now();
        let rows: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .find(task_id)
                    .filter(task_executions::claimed_by.eq(Some(old_runner)))
                    .filter(task_executions::fleet_dispatch_claimed_by.eq(Some(old_runner)))
                    .filter(task_executions::heartbeat_at.lt(Some(cutoff)))
                    .filter(task_executions::status.eq_any(vec!["Running", "Ready"])),
            )
            .set((
                task_executions::claimed_by.eq(Some(new_runner)),
                task_executions::fleet_dispatch_claimed_by.eq(Some(new_runner)),
                task_executions::heartbeat_at.eq(Some(now)),
                task_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(rows > 0)
    }

    /// Give a lost, stale fleet dispatch back to the stale claim sweeper
    /// (CLOACINA-T-1084). The function clears the fleet dispatch columns while
    /// `old_runner` still holds the claim and the claim is still stale. The
    /// sweeper then recovers the row as any stale claim, with its recovery
    /// count and cap. Returns `true` when this call cleared them.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn hand_back_lost_fleet_dispatch(
        &self,
        task_id: UniversalUuid,
        old_runner: UniversalUuid,
        threshold: std::time::Duration,
    ) -> Result<bool, ValidationError> {
        let cutoff = stale_cutoff(threshold);
        let now = UniversalTimestamp::now();
        let rows: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .find(task_id)
                    .filter(task_executions::claimed_by.eq(Some(old_runner)))
                    .filter(task_executions::heartbeat_at.lt(Some(cutoff))),
            )
            .set((
                task_executions::fleet_dispatch_id.eq(None::<String>),
                task_executions::fleet_packet_row_id.eq(None::<i64>),
                task_executions::fleet_dispatch_claimed_by.eq(None::<UniversalUuid>),
                task_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(rows > 0)
    }

    /// `find_stale_claims` without the rows whose
    /// claim recorded their fleet dispatch (CLOACINA-T-1084, CLOACINA-T-1136;
    /// see `in_recorded_fleet_dispatch`). A row whose dispatch columns name a
    /// dispatch of another claim is in the result: no takeover waits for it.
    ///
    /// A runner uses it when its fleet executor takes over those rows itself.
    /// A fleet dispatch whose executor stopped can still be in flight on an
    /// agent. To make it `Ready` would send the task a second time. The fleet
    /// executor gives the lost ones back: it clears the columns.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn find_stale_claims_outside_fleet_dispatches(
        &self,
        threshold: std::time::Duration,
    ) -> Result<Vec<StaleClaim>, ValidationError> {
        self.stale_claims(threshold, true).await
    }

    /// Find tasks with stale claims (heartbeat older than threshold).
    ///
    /// Returns tasks where `claimed_by` is not NULL and `heartbeat_at` is
    /// older than `now - threshold`.
    ///
    /// Covers `Running` AND `Ready` rows (CLOACINA-T-0914). `claim_for_runner`
    /// takes the claim while the task is still `Ready`. The status changes to
    /// `Running` only at `mark_started`, after the semaphore wait. A crash in
    /// that window left a `Ready` row with a claim. Before this change, neither
    /// this sweeper (then `Running` only) nor dispatch (`claimed_by IS NULL`)
    /// touched it. The heartbeat starts at claim time, so a stale heartbeat
    /// shows a dead runner in both states.
    ///
    /// A terminal row can also keep a claim: a crash after the terminal write,
    /// before the release. Such a row must NOT go back to `Ready`. Thus the
    /// query uses a status list, not only the presence of a claim.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn find_stale_claims(
        &self,
        threshold: std::time::Duration,
    ) -> Result<Vec<StaleClaim>, ValidationError> {
        self.stale_claims(threshold, false).await
    }

    async fn stale_claims(
        &self,
        threshold: std::time::Duration,
        outside_fleet_dispatches: bool,
    ) -> Result<Vec<StaleClaim>, ValidationError> {
        let cutoff = stale_cutoff(threshold);

        let stale: Vec<UnifiedTaskExecution> = crate::interact_on_backend!(self.dal, |conn| {
            task_executions::table
                .filter(task_executions::claimed_by.is_not_null())
                .filter(task_executions::heartbeat_at.lt(Some(cutoff)))
                .filter(task_executions::status.eq_any(vec!["Running", "Ready"]))
                .load(conn)
        })?;

        Ok(stale
            .into_iter()
            .filter(|t| !(outside_fleet_dispatches && in_recorded_fleet_dispatch(t)))
            .filter_map(|t| {
                Some(StaleClaim {
                    task_id: t.id,
                    claimed_by: t.claimed_by?,
                    heartbeat_at: t.heartbeat_at?.0,
                    recovery_attempts: t.recovery_attempts,
                })
            })
            .collect())
    }

    /// The `Running` tasks that no runner has a claim on, with no write for
    /// `limit` (CLOACINA-T-1770). No heartbeat tells if the body of such a task
    /// still runs. So the caller ends the task and does not run it again.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn find_unclaimed_running(
        &self,
        limit: std::time::Duration,
    ) -> Result<Vec<UniversalUuid>, ValidationError> {
        let cutoff = stale_cutoff(limit);
        Ok(crate::interact_on_backend!(self.dal, |conn| {
            task_executions::table
                .filter(task_executions::status.eq("Running"))
                .filter(task_executions::claimed_by.is_null())
                .filter(task_executions::updated_at.lt(cutoff))
                .select(task_executions::id)
                .load(conn)
        })?)
    }

    /// Retrieves the `Ready` tasks that are due: `retry_at` is NULL or has
    /// passed. It leaves out claimed tasks and the tasks of cancelled
    /// executions.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn get_ready_for_retry(&self) -> Result<Vec<TaskExecution>, ValidationError> {
        let now = UniversalTimestamp::now();
        let ready_tasks: Vec<UnifiedTaskExecution> =
            crate::interact_on_backend!(self.dal, |conn| {
                task_executions::table
                    .filter(task_executions::status.eq("Ready"))
                    .filter(
                        task_executions::retry_at
                            .is_null()
                            .or(task_executions::retry_at.le(now)),
                    )
                    // CLOACINA-T-0745: exclude already-claimed (in-flight) tasks so
                    // fire-and-forget dispatch doesn't re-select a task whose
                    // dispatch is still running. `claim_for_runner` only sets
                    // claimed_by (status stays Ready until the executor stamps the
                    // start with `mark_started`, which makes it Running), and
                    // the claim is released (claimed_by -> NULL) on every executor
                    // exit BEFORE a retry re-marks the task Ready — so fresh and
                    // retried Ready tasks (claimed_by NULL) are still selected,
                    // while in-flight ones are skipped. claim_for_runner's atomic
                    // CAS remains the exactly-once guard for the residual race.
                    .filter(task_executions::claimed_by.is_null())
                    // CLOACINA-T-1166: no task of a cancelled run starts.
                    .filter(task_executions::workflow_execution_id.ne_all(cancelled_runs()))
                    .load(conn)
            })?;

        Ok(ready_tasks.into_iter().map(Into::into).collect())
    }

    /// The waiting set (CLOACINA-T-1045): every `Ready`, unclaimed task that
    /// is due. It also has each task that a put-off for capacity holds: its
    /// `retry_at` is in the future, but it waits since before now. A retry in
    /// backoff is not in the set: it waits from its due time. The set leaves
    /// out the tasks of cancelled executions.
    ///
    /// The rows come in the order of the stored priorities: workflow
    /// priority, task priority, time waited. The scheduler loop applies
    /// ageing and decides which of them to dispatch
    /// (`execution_planner::priority::dispatch_order`).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn get_waiting_for_dispatch(&self) -> Result<Vec<TaskExecution>, ValidationError> {
        let now = UniversalTimestamp::now();
        let waiting: Vec<UnifiedTaskExecution> = crate::interact_on_backend!(self.dal, |conn| {
            task_executions::table
                .filter(task_executions::status.eq("Ready"))
                .filter(
                    task_executions::retry_at
                        .is_null()
                        .or(task_executions::retry_at.le(now))
                        .or(task_executions::waiting_since.le(now)),
                )
                .filter(task_executions::claimed_by.is_null())
                // CLOACINA-T-1166: no task of a cancelled run starts.
                .filter(task_executions::workflow_execution_id.ne_all(cancelled_runs()))
                .order((
                    task_executions::workflow_priority.asc(),
                    task_executions::task_priority.asc(),
                    task_executions::waiting_since.asc(),
                    task_executions::created_at.asc(),
                ))
                .load(conn)
        })?;

        Ok(waiting.into_iter().map(Into::into).collect())
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod defer_dispatch_after_start_tests {
    use crate::dal::DAL;
    use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
    use crate::models::task_execution::{NewTaskExecution, TaskExecution};
    use crate::models::workflow_execution::NewWorkflowExecution;
    use chrono::{Duration, Utc};

    async fn unique_dal() -> DAL {
        let db = crate::database::test_database().await;
        DAL::new(db)
    }

    /// A `Ready` task on attempt 2 of 3.
    async fn ready_task(dal: &DAL) -> UniversalUuid {
        let workflow_id = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "refused_workflow".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        dal.task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: workflow_id,
                task_name: "refused".into(),
                status: "Ready".into(),
                attempt: 2,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap()
            .id
    }

    async fn row(dal: &DAL, task_id: UniversalUuid) -> TaskExecution {
        dal.task_execution().get_by_id(task_id).await.unwrap()
    }

    fn in_seconds(seconds: i64) -> UniversalTimestamp {
        UniversalTimestamp(Utc::now() + Duration::seconds(seconds))
    }

    /// What the fleet executor does up to the agent's refusal: claim, read the
    /// wait, stamp the start. Returns the wait it read.
    async fn claim_and_start(
        dal: &DAL,
        task_id: UniversalUuid,
        runner: UniversalUuid,
    ) -> Option<UniversalTimestamp> {
        dal.task_execution()
            .claim_for_runner(task_id, runner)
            .await
            .unwrap();
        let waiting_before = row(dal, task_id).await.waiting_since;
        dal.task_execution().mark_started(task_id).await.unwrap();
        waiting_before
    }

    fn reason(code: &str) -> cloacina_api_types::TaskWaitReason {
        cloacina_api_types::TaskWaitReason::new(code, format!("because {code}"))
    }

    fn reason_of(task: &TaskExecution) -> (Option<&str>, Option<&str>) {
        (task.wait_reason.as_deref(), task.wait_message.as_deref())
    }

    /// CLOACINA-T-1148: a put-off records why; the next put-off replaces it;
    /// placement on an agent clears it.
    #[tokio::test]
    async fn a_put_off_records_why_and_placement_clears_it() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        assert_eq!(reason_of(&row(&dal, task_id).await), (None, None));

        let te = dal.task_execution();
        assert!(
            te.defer_dispatch_because(task_id, in_seconds(2), Some(&reason("no_agent")))
                .await
                .unwrap()
        );
        assert_eq!(
            reason_of(&row(&dal, task_id).await),
            (Some("no_agent"), Some("because no_agent"))
        );
        assert!(
            te.defer_dispatch_because(task_id, in_seconds(2), Some(&reason("no_capacity")))
                .await
                .unwrap()
        );
        assert_eq!(
            reason_of(&row(&dal, task_id).await),
            (Some("no_capacity"), Some("because no_capacity"))
        );

        let runner = UniversalUuid::new_v4();
        te.claim_for_runner(task_id, runner).await.unwrap();
        assert!(
            te.place_on_fleet_agent(task_id, runner, "a1", None, None)
                .await
                .unwrap()
        );
        assert_eq!(reason_of(&row(&dal, task_id).await), (None, None));
    }

    /// CLOACINA-T-1148: a refusal after the start records why; the next
    /// start and the end of the task clear it.
    #[tokio::test]
    async fn a_refused_dispatch_records_why_and_the_start_and_the_end_clear_it() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let runner = UniversalUuid::new_v4();
        let waiting_before = claim_and_start(&dal, task_id, runner).await;
        let te = dal.task_execution();
        assert!(
            te.defer_dispatch_after_start_because(
                task_id,
                runner,
                in_seconds(2),
                waiting_before,
                &reason("agent_refused"),
            )
            .await
            .unwrap()
        );
        let after = row(&dal, task_id).await;
        assert_eq!(after.status, "Ready");
        assert_eq!(
            reason_of(&after),
            (Some("agent_refused"), Some("because agent_refused"))
        );

        assert!(
            te.defer_dispatch_after_fetch_refusal_because(
                task_id,
                runner,
                in_seconds(2),
                waiting_before,
                in_seconds(0),
                Some(&reason("artifact_fetch")),
            )
            .await
            .unwrap()
        );
        assert_eq!(
            reason_of(&row(&dal, task_id).await).0,
            Some("artifact_fetch")
        );

        te.mark_started(task_id).await.unwrap();
        assert_eq!(reason_of(&row(&dal, task_id).await), (None, None));

        // A task that ends while it waits has no reason either.
        let other = ready_task(&dal).await;
        te.defer_dispatch_because(other, in_seconds(2), Some(&reason("no_agent")))
            .await
            .unwrap();
        te.mark_failed(other, "gave up", None).await.unwrap();
        assert_eq!(reason_of(&row(&dal, other).await), (None, None));
    }

    /// The claim heartbeat writes the same row on another connection. A put-off
    /// waits for it and keeps its reason (CLOACINA-T-1369). In a plain SQLite
    /// transaction, a heartbeat between the read and the write of the put-off
    /// fails the write at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_put_off_waits_for_the_claim_heartbeat() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let runner = UniversalUuid::new_v4();
        dal.task_execution()
            .claim_for_runner(task_id, runner)
            .await
            .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let (started, first_beat) = tokio::sync::oneshot::channel();
        let heartbeats = tokio::spawn({
            let (dal, stop) = (dal.clone(), stop.clone());
            async move {
                let mut started = Some(started);
                while !stop.load(Ordering::SeqCst) {
                    dal.task_execution()
                        .heartbeat(task_id, runner)
                        .await
                        .expect("the heartbeat");
                    if let Some(started) = started.take() {
                        let _ = started.send(());
                    }
                }
            }
        });
        first_beat.await.unwrap();

        let mut errors = Vec::new();
        for _ in 0..200 {
            if let Err(e) = dal
                .task_execution()
                .defer_dispatch_because(task_id, in_seconds(2), Some(&reason("no_agent")))
                .await
            {
                errors.push(e.to_string());
            }
        }
        stop.store(true, Ordering::SeqCst);
        heartbeats.await.unwrap();

        assert!(
            errors.is_empty(),
            "{} of 200 put-offs failed: {}",
            errors.len(),
            errors[0]
        );
        assert_eq!(reason_of(&row(&dal, task_id).await).0, Some("no_agent"));
    }

    #[tokio::test]
    async fn defer_dispatch_does_not_change_a_started_task() {
        // The hole of CLOACINA-T-1043: the deferral of CLOACINA-T-1012 is for
        // a `Ready` task only.
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        claim_and_start(&dal, task_id, UniversalUuid::new_v4()).await;

        let changed = dal
            .task_execution()
            .defer_dispatch(task_id, in_seconds(2))
            .await
            .unwrap();

        assert!(!changed);
        assert_eq!(row(&dal, task_id).await.status, "Running");
    }

    #[tokio::test]
    async fn a_started_task_goes_back_to_ready_with_its_attempt_and_its_wait() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let runner = UniversalUuid::new_v4();
        let waiting_before = claim_and_start(&dal, task_id, runner).await;
        assert!(waiting_before.is_some());
        let started = row(&dal, task_id).await;
        assert_eq!(started.status, "Running");
        assert!(started.started_at.is_some());
        assert_eq!(started.waiting_since, None);

        let changed = dal
            .task_execution()
            .defer_dispatch_after_start(task_id, runner, in_seconds(-1), waiting_before)
            .await
            .unwrap();

        assert!(changed);
        let after = row(&dal, task_id).await;
        assert_eq!(after.status, "Ready");
        assert_eq!(after.attempt, 2);
        assert_eq!(after.started_at, None);
        assert_eq!(after.waiting_since, waiting_before);
        assert_eq!(
            after.claimed_by,
            Some(runner),
            "the caller releases the claim"
        );

        // Counted as waiting again, and in the scheduler's read once the
        // claim is released and the delay is over.
        let stats = dal.task_execution().waiting_task_stats().await.unwrap();
        assert_eq!(stats.count, 1);
        dal.task_execution()
            .release_runner_claim(task_id, runner)
            .await
            .unwrap();
        let ready = dal.task_execution().get_ready_for_retry().await.unwrap();
        assert!(ready.iter().any(|task| task.id == task_id));
    }

    #[tokio::test]
    async fn a_task_whose_start_was_not_stamped_keeps_the_wait_it_has() {
        // `mark_started` is best-effort in the fleet executor. When it did not
        // apply, the row is still `Ready` with its `waiting_since`.
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let runner = UniversalUuid::new_v4();
        dal.task_execution()
            .claim_for_runner(task_id, runner)
            .await
            .unwrap();
        let waiting_before = row(&dal, task_id).await.waiting_since;

        let changed = dal
            .task_execution()
            .defer_dispatch_after_start(task_id, runner, in_seconds(2), None)
            .await
            .unwrap();

        assert!(changed);
        let after = row(&dal, task_id).await;
        assert_eq!(after.status, "Ready");
        assert_eq!(after.waiting_since, waiting_before);
        assert!(after.retry_at.is_some());
    }

    #[tokio::test]
    async fn a_started_task_with_no_wait_on_record_waits_from_now() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let runner = UniversalUuid::new_v4();
        claim_and_start(&dal, task_id, runner).await;
        let before = Utc::now() - Duration::seconds(1);

        dal.task_execution()
            .defer_dispatch_after_start(task_id, runner, in_seconds(2), None)
            .await
            .unwrap();

        let since = row(&dal, task_id).await.waiting_since.expect("a wait");
        assert!(since.0 >= before);
    }

    #[tokio::test]
    async fn a_task_claimed_by_another_runner_is_not_changed() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let owner = UniversalUuid::new_v4();
        let waiting_before = claim_and_start(&dal, task_id, owner).await;

        let changed = dal
            .task_execution()
            .defer_dispatch_after_start(
                task_id,
                UniversalUuid::new_v4(),
                in_seconds(2),
                waiting_before,
            )
            .await
            .unwrap();

        assert!(!changed);
        let after = row(&dal, task_id).await;
        assert_eq!(after.status, "Running");
        assert!(after.started_at.is_some());
    }

    #[tokio::test]
    async fn a_task_in_an_end_state_is_not_changed() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let runner = UniversalUuid::new_v4();
        let waiting_before = claim_and_start(&dal, task_id, runner).await;
        dal.task_execution()
            .mark_failed(task_id, "failed elsewhere", Some(runner))
            .await
            .unwrap();

        let changed = dal
            .task_execution()
            .defer_dispatch_after_start(task_id, runner, in_seconds(2), waiting_before)
            .await
            .unwrap();

        assert!(!changed);
        assert_eq!(row(&dal, task_id).await.status, "Failed");
    }

    #[tokio::test]
    async fn an_unknown_task_is_not_an_error() {
        let dal = unique_dal().await;
        let changed = dal
            .task_execution()
            .defer_dispatch_after_start(
                UniversalUuid::new_v4(),
                UniversalUuid::new_v4(),
                in_seconds(2),
                None,
            )
            .await
            .unwrap();
        assert!(!changed);
    }

    // CLOACINA-T-1064: the wait for the package artifact.

    /// `stored` is `expected`, to the precision the database keeps.
    fn is_time(stored: Option<UniversalTimestamp>, expected: UniversalTimestamp) -> bool {
        stored.is_some_and(|at| (at.0 - expected.0).num_milliseconds().abs() < 5)
    }

    #[tokio::test]
    async fn a_capacity_deferral_does_not_stamp_the_fetch_wait() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let runner = UniversalUuid::new_v4();
        let waiting_before = claim_and_start(&dal, task_id, runner).await;

        dal.task_execution()
            .defer_dispatch_after_start(task_id, runner, in_seconds(2), waiting_before)
            .await
            .unwrap();

        assert_eq!(row(&dal, task_id).await.artifact_fetch_wait_since, None);
    }

    #[tokio::test]
    async fn the_first_fetch_refusal_stamps_the_fetch_wait_and_the_next_ones_keep_it() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let runner = UniversalUuid::new_v4();
        let first = in_seconds(-40);

        let waiting_before = claim_and_start(&dal, task_id, runner).await;
        let changed = dal
            .task_execution()
            .defer_dispatch_after_fetch_refusal(
                task_id,
                runner,
                in_seconds(2),
                waiting_before,
                first,
            )
            .await
            .unwrap();
        assert!(changed);

        let after = row(&dal, task_id).await;
        assert_eq!(after.status, "Ready");
        assert_eq!(after.attempt, 2, "the attempt is kept");
        assert_eq!(after.started_at, None);
        assert_eq!(after.waiting_since, waiting_before);
        assert!(is_time(after.artifact_fetch_wait_since, first));
        let stamped = after.artifact_fetch_wait_since;

        // The next refusal, and a refusal for capacity between them, keep
        // the first time.
        dal.task_execution()
            .release_runner_claim(task_id, runner)
            .await
            .unwrap();
        let waiting_before = claim_and_start(&dal, task_id, runner).await;
        dal.task_execution()
            .defer_dispatch_after_start(task_id, runner, in_seconds(2), waiting_before)
            .await
            .unwrap();
        assert_eq!(row(&dal, task_id).await.artifact_fetch_wait_since, stamped);
        dal.task_execution()
            .release_runner_claim(task_id, runner)
            .await
            .unwrap();
        let waiting_before = claim_and_start(&dal, task_id, runner).await;
        dal.task_execution()
            .defer_dispatch_after_fetch_refusal(
                task_id,
                runner,
                in_seconds(2),
                waiting_before,
                in_seconds(0),
            )
            .await
            .unwrap();
        assert_eq!(row(&dal, task_id).await.artifact_fetch_wait_since, stamped);
    }

    #[tokio::test]
    async fn a_scheduled_retry_clears_the_fetch_wait() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let runner = UniversalUuid::new_v4();
        let waiting_before = claim_and_start(&dal, task_id, runner).await;
        dal.task_execution()
            .defer_dispatch_after_fetch_refusal(
                task_id,
                runner,
                in_seconds(2),
                waiting_before,
                in_seconds(-40),
            )
            .await
            .unwrap();
        assert!(row(&dal, task_id).await.artifact_fetch_wait_since.is_some());

        dal.task_execution()
            .schedule_retry(task_id, in_seconds(5), 3, None)
            .await
            .unwrap();

        let after = row(&dal, task_id).await;
        assert_eq!(after.attempt, 3);
        assert_eq!(
            after.artifact_fetch_wait_since, None,
            "a new attempt gets the full wait"
        );
    }

    /// CLOACINA-T-1613: the retry event has the message of the failed
    /// attempt, with no traceback. With no error text, it has no `error`.
    #[tokio::test]
    async fn the_retry_event_has_the_error_of_the_failed_attempt() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let failure = crate::error_details::with_error_details("no route", "Traceback: one");
        dal.task_execution()
            .schedule_retry(task_id, in_seconds(5), 2, Some(&failure))
            .await
            .unwrap();
        dal.task_execution()
            .schedule_retry(task_id, in_seconds(5), 3, None)
            .await
            .unwrap();

        let workflow = row(&dal, task_id).await.workflow_execution_id;
        let events: Vec<serde_json::Value> = dal
            .execution_event()
            .list_by_workflow(workflow)
            .await
            .unwrap()
            .into_iter()
            .filter(|event| event.event_type == "task_retry_scheduled")
            .map(|event| serde_json::from_str(&event.event_data.unwrap()).unwrap())
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["attempt"], 2);
        assert_eq!(events[0]["error"], "no route");
        assert_eq!(events[1]["attempt"], 3);
        assert!(events[1].get("error").is_none(), "{}", events[1]);
    }

    #[tokio::test]
    async fn a_fetch_refusal_of_a_task_claimed_by_another_runner_changes_nothing() {
        let dal = unique_dal().await;
        let task_id = ready_task(&dal).await;
        let waiting_before = claim_and_start(&dal, task_id, UniversalUuid::new_v4()).await;

        let changed = dal
            .task_execution()
            .defer_dispatch_after_fetch_refusal(
                task_id,
                UniversalUuid::new_v4(),
                in_seconds(2),
                waiting_before,
                in_seconds(0),
            )
            .await
            .unwrap();

        assert!(!changed);
        let after = row(&dal, task_id).await;
        assert_eq!(after.status, "Running");
        assert_eq!(after.artifact_fetch_wait_since, None);
    }
}

/// CLOACINA-T-1084: the fleet dispatch on the task row, and the takeover of
/// a stale one.
#[cfg(all(test, feature = "sqlite"))]
mod fleet_dispatch_tests {
    use crate::dal::DAL;
    use crate::database::schema::unified::task_executions;
    use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
    use crate::models::task_execution::{NewTaskExecution, TaskExecution};
    use crate::models::workflow_execution::NewWorkflowExecution;
    use diesel::prelude::*;
    use std::time::Duration;

    const STALE: Duration = Duration::from_secs(60);

    async fn unique_dal() -> DAL {
        let db = crate::database::test_database().await;
        DAL::new(db)
    }

    /// A task that `runner` claimed and started, in the fleet dispatch `d1`
    /// with outbox row 7.
    async fn dispatched_task(dal: &DAL, runner: UniversalUuid) -> UniversalUuid {
        let workflow_id = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "wf".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        let task_id = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: workflow_id,
                task_name: "t".into(),
                status: "Ready".into(),
                attempt: 1,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap()
            .id;
        dal.task_execution()
            .claim_for_runner(task_id, runner)
            .await
            .unwrap();
        assert!(
            dal.task_execution()
                .mark_started_in_fleet_dispatch(task_id, runner, "d1", 7)
                .await
                .unwrap()
        );
        task_id
    }

    async fn row(dal: &DAL, task_id: UniversalUuid) -> TaskExecution {
        dal.task_execution().get_by_id(task_id).await.unwrap()
    }

    /// Make the claim's heartbeat `seconds` old: its runner stopped.
    async fn age_heartbeat(dal: &DAL, task_id: UniversalUuid, seconds: i64) {
        let at = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(seconds));
        let aged: Result<usize, diesel::result::Error> = crate::interact_on_backend!(dal, |conn| {
            diesel::update(task_executions::table.find(task_id))
                .set(task_executions::heartbeat_at.eq(Some(at)))
                .execute(conn)
        });
        assert_eq!(aged.unwrap(), 1);
    }

    #[tokio::test]
    async fn the_dispatch_is_recorded_under_the_claim_and_cleared_with_it() {
        let dal = unique_dal().await;
        let runner = UniversalUuid::new_v4();
        let task_id = dispatched_task(&dal, runner).await;
        let task = row(&dal, task_id).await;
        assert_eq!(task.status, "Running");
        assert!(task.started_at.is_some());
        assert_eq!(task.waiting_since, None);
        assert_eq!(task.fleet_dispatch_id.as_deref(), Some("d1"));
        assert_eq!(task.fleet_packet_row_id, Some(7));
        assert_eq!(task.fleet_dispatch_claimed_by, Some(runner));

        // Another runner cannot write it.
        assert!(
            !dal.task_execution()
                .mark_started_in_fleet_dispatch(task_id, UniversalUuid::new_v4(), "d2", 8)
                .await
                .unwrap()
        );
        assert_eq!(
            row(&dal, task_id).await.fleet_dispatch_id.as_deref(),
            Some("d1")
        );

        let tasks = dal.task_execution();
        assert!(tasks.mark_completed(task_id, Some(runner)).await.unwrap());
        assert!(tasks.release_runner_claim(task_id, runner).await.unwrap());
        let task = row(&dal, task_id).await;
        assert_eq!(task.fleet_dispatch_id, None);
        assert_eq!(task.fleet_packet_row_id, None);
        assert_eq!(task.fleet_dispatch_claimed_by, None);
    }

    /// CLOACINA-T-1349: when a takeover moves the claim to another runner, the
    /// first runner releases nothing: the new claim and its dispatch stay.
    #[tokio::test]
    async fn a_runner_releases_only_its_own_claim() {
        let dal = unique_dal().await;
        let first = UniversalUuid::new_v4();
        let task_id = dispatched_task(&dal, first).await;
        age_heartbeat(&dal, task_id, 120).await;
        let second = UniversalUuid::new_v4();
        let tasks = dal.task_execution();
        assert!(
            tasks
                .take_over_stale_claim(task_id, first, second, STALE)
                .await
                .unwrap()
        );

        assert!(
            !tasks.release_runner_claim(task_id, first).await.unwrap(),
            "the first runner's claim is gone: nothing to release"
        );
        let task = row(&dal, task_id).await;
        assert_eq!(task.claimed_by, Some(second));
        assert!(task.heartbeat_at.is_some());
        assert_eq!(task.fleet_dispatch_id.as_deref(), Some("d1"));
        assert_eq!(task.fleet_packet_row_id, Some(7));
        assert_eq!(task.fleet_dispatch_claimed_by, Some(second));

        assert!(tasks.mark_completed(task_id, Some(second)).await.unwrap());
        assert!(tasks.release_runner_claim(task_id, second).await.unwrap());
        let task = row(&dal, task_id).await;
        assert_eq!(task.claimed_by, None);
        assert_eq!(task.fleet_dispatch_id, None);
    }

    /// Write the claim as a runner of the previous release does: it knows
    /// no dispatch columns and leaves them as they are. Its heartbeat is
    /// stale (CLOACINA-T-1136).
    async fn claim_as_previous_release(dal: &DAL, task_id: UniversalUuid, runner: UniversalUuid) {
        let at = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(120));
        let claimed: Result<usize, diesel::result::Error> =
            crate::interact_on_backend!(dal, |conn| {
                diesel::update(task_executions::table.find(task_id))
                    .set((
                        task_executions::claimed_by.eq(Some(runner)),
                        task_executions::heartbeat_at.eq(Some(at)),
                    ))
                    .execute(conn)
            });
        assert_eq!(claimed.unwrap(), 1);
    }

    /// No takeover takes a stale row, and the sweeper sweeps it, also the
    /// sweeper of a fleet runner.
    async fn assert_swept_not_taken_over(
        dal: &DAL,
        task_id: UniversalUuid,
        stale_runner: UniversalUuid,
    ) {
        let tasks = dal.task_execution();
        assert!(
            tasks
                .find_stale_fleet_dispatches(STALE)
                .await
                .unwrap()
                .is_empty(),
            "a dispatch not recorded under the claim is not taken over"
        );
        assert!(
            !tasks
                .take_over_stale_claim(task_id, stale_runner, UniversalUuid::new_v4(), STALE)
                .await
                .unwrap()
        );
        let swept = tasks
            .find_stale_claims_outside_fleet_dispatches(STALE)
            .await
            .unwrap();
        assert_eq!(swept.len(), 1);
        assert_eq!(swept[0].task_id, task_id);
        assert_eq!(swept[0].claimed_by, stale_runner);
    }

    #[tokio::test]
    async fn a_dispatch_left_under_the_claim_of_a_previous_release_runner_is_swept() {
        let dal = unique_dal().await;
        let task_id = dispatched_task(&dal, UniversalUuid::new_v4()).await;
        let old_release = UniversalUuid::new_v4();
        claim_as_previous_release(&dal, task_id, old_release).await;

        assert_swept_not_taken_over(&dal, task_id, old_release).await;
    }

    /// A row the previous release wrote as a whole: a dispatch id and no
    /// runner recorded with it.
    #[tokio::test]
    async fn a_dispatch_with_no_runner_recorded_is_swept() {
        let dal = unique_dal().await;
        let runner = UniversalUuid::new_v4();
        let task_id = dispatched_task(&dal, runner).await;
        let cleared: Result<usize, diesel::result::Error> =
            crate::interact_on_backend!(dal, |conn| {
                diesel::update(task_executions::table.find(task_id))
                    .set(task_executions::fleet_dispatch_claimed_by.eq(None::<UniversalUuid>))
                    .execute(conn)
            });
        assert_eq!(cleared.unwrap(), 1);
        age_heartbeat(&dal, task_id, 120).await;

        assert_swept_not_taken_over(&dal, task_id, runner).await;
    }

    #[tokio::test]
    async fn a_stale_fleet_dispatch_is_found_and_left_out_of_the_other_stale_claims() {
        let dal = unique_dal().await;
        let task_id = dispatched_task(&dal, UniversalUuid::new_v4()).await;
        let tasks = dal.task_execution();

        // A live heartbeat: nothing is stale.
        assert!(
            tasks
                .find_stale_fleet_dispatches(STALE)
                .await
                .unwrap()
                .is_empty()
        );

        age_heartbeat(&dal, task_id, 120).await;
        let found = tasks.find_stale_fleet_dispatches(STALE).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, task_id);
        assert_eq!(found[0].fleet_dispatch_id.as_deref(), Some("d1"));

        // The sweeper's read sees it, unless it leaves fleet dispatches out.
        assert_eq!(tasks.find_stale_claims(STALE).await.unwrap().len(), 1);
        assert!(
            tasks
                .find_stale_claims_outside_fleet_dispatches(STALE)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn one_runner_takes_over_a_stale_claim_and_a_live_one_keeps_it() {
        let dal = unique_dal().await;
        let old = UniversalUuid::new_v4();
        let task_id = dispatched_task(&dal, old).await;
        let tasks = dal.task_execution();
        let (b, c) = (UniversalUuid::new_v4(), UniversalUuid::new_v4());

        // Not stale yet: no takeover.
        assert!(
            !tasks
                .take_over_stale_claim(task_id, old, b, STALE)
                .await
                .unwrap()
        );

        age_heartbeat(&dal, task_id, 120).await;
        assert!(
            tasks
                .take_over_stale_claim(task_id, old, b, STALE)
                .await
                .unwrap()
        );
        // The second replica finds the claim moved.
        assert!(
            !tasks
                .take_over_stale_claim(task_id, old, c, STALE)
                .await
                .unwrap()
        );

        let task = row(&dal, task_id).await;
        assert_eq!(task.claimed_by, Some(b));
        assert_eq!(
            task.fleet_dispatch_claimed_by,
            Some(b),
            "the dispatch is recorded under the new claim"
        );
        assert!(
            task.heartbeat_at
                .is_some_and(|at| (chrono::Utc::now() - at.0).num_seconds() < 5)
        );
        assert_eq!(task.status, "Running");
        assert_eq!(
            task.fleet_dispatch_id.as_deref(),
            Some("d1"),
            "the dispatch goes on"
        );
        assert!(
            tasks
                .find_stale_fleet_dispatches(STALE)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_lost_dispatch_handed_back_is_an_ordinary_stale_claim() {
        let dal = unique_dal().await;
        let old = UniversalUuid::new_v4();
        let task_id = dispatched_task(&dal, old).await;
        let tasks = dal.task_execution();
        age_heartbeat(&dal, task_id, 120).await;

        // Another runner's claim is not handed back.
        assert!(
            !tasks
                .hand_back_lost_fleet_dispatch(task_id, UniversalUuid::new_v4(), STALE)
                .await
                .unwrap()
        );
        assert!(
            tasks
                .hand_back_lost_fleet_dispatch(task_id, old, STALE)
                .await
                .unwrap()
        );

        let task = row(&dal, task_id).await;
        assert_eq!(task.fleet_dispatch_id, None);
        assert_eq!(task.fleet_packet_row_id, None);
        assert_eq!(
            task.claimed_by,
            Some(old),
            "the claim stays for the sweeper"
        );
        let swept = tasks
            .find_stale_claims_outside_fleet_dispatches(STALE)
            .await
            .unwrap();
        assert_eq!(swept.len(), 1);
        assert_eq!(swept[0].claimed_by, old);
    }

    /// CLOACINA-T-1350: the scheduler of a second replica read the task as
    /// Ready. Its dispatch comes to the claim after the first dispatch
    /// completed the task and released its claim. No runner claims the task
    /// again: its body does not start a second time.
    #[tokio::test]
    async fn a_completed_task_is_not_claimed_by_a_late_dispatch() {
        let dal = unique_dal().await;
        let first = UniversalUuid::new_v4();
        let task_id = dispatched_task(&dal, first).await;
        let tasks = dal.task_execution();
        assert!(tasks.mark_completed(task_id, Some(first)).await.unwrap());
        tasks.release_runner_claim(task_id, first).await.unwrap();

        let late = UniversalUuid::new_v4();
        assert_eq!(
            tasks.claim_for_runner(task_id, late).await.unwrap(),
            crate::dal::unified::task_execution::RunnerClaimResult::AlreadyClaimed,
            "a completed task is not claimed again"
        );
        assert!(
            !tasks
                .mark_started_in_fleet_dispatch(task_id, late, "d2", 8)
                .await
                .unwrap()
        );
        let task = row(&dal, task_id).await;
        assert_eq!(task.status, "Completed");
        assert_eq!(task.claimed_by, None);
        assert_eq!(task.fleet_dispatch_id, None);
    }
}
