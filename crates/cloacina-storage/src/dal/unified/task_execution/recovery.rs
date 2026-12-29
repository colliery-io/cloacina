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

//! Recovery operations for orphaned and failed tasks.

use super::claiming::{no_claim, release_stale_claim};
use super::{RetryStats, StaleClaim, TaskExecutionDAL};
use crate::database::schema::unified::task_executions;
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::error::ValidationError;
use crate::models::task_execution::TaskExecution;
use diesel::prelude::*;

impl<'a> TaskExecutionDAL<'a> {
    // NOTE (CLOACINA-T-0914): `get_orphaned_tasks` (an unfiltered scan of all
    // Running rows, claim-blind) was removed — it had no production callers
    // and misleadingly suggested a recovery path that doesn't exist. Orphan
    // recovery is the StaleClaimSweeper's job: heartbeat-based, claim-aware,
    // and capped via `reset_stale_claim` / `abandon_stale_claim`.

    /// Releases a stale claim and sets its `Ready` or `Running` task back to
    /// "Ready", in one transaction (CLOACINA-T-1710). No other runner can claim
    /// the task in between, and a failure leaves the claim for the next sweep.
    /// The call returns `false` and changes nothing when the task has ended
    /// (CLOACINA-T-1704). It does the same when the claim changed since the
    /// read: another runner has it, or its runner sent a heartbeat.
    ///
    /// It clears `started_at`, adds one to `recovery_attempts` and sets
    /// `last_recovery_at`. `waiting_since` (CLOACINA-T-1036): a task that is
    /// still `Ready` keeps its value, so its wait does not restart. This is a
    /// task whose runner died between the claim and the start. Any other task
    /// waits from now.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when an
    /// update of the transaction fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn reset_stale_claim(&self, claim: &StaleClaim) -> Result<bool, ValidationError> {
        use crate::database::WriteTransaction;

        let claim = claim.clone();
        let now = UniversalTimestamp::now();
        let applied = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<bool, diesel::result::Error, _>(|conn| {
                // The release locks the row before the read.
                if release_stale_claim!(conn, claim, now)? == 0 {
                    return Ok(false);
                }
                let (status, waiting_since): (String, Option<UniversalTimestamp>) =
                    task_executions::table
                        .find(claim.task_id)
                        .select((task_executions::status, task_executions::waiting_since))
                        .first(conn)?;
                let waiting_since = match waiting_since {
                    Some(since) if status == "Ready" => since,
                    _ => now,
                };
                diesel::update(task_executions::table.find(claim.task_id))
                    .set((
                        task_executions::status.eq("Ready"),
                        task_executions::started_at.eq(None::<UniversalTimestamp>),
                        task_executions::waiting_since.eq(Some(waiting_since)),
                        task_executions::recovery_attempts
                            .eq(task_executions::recovery_attempts + 1),
                        task_executions::last_recovery_at.eq(Some(now)),
                        task_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;
                Ok(true)
            })
        })?;

        Ok(applied)
    }

    /// Calculates retry statistics for a specific workflow execution.
    ///
    /// # Errors
    ///
    /// Returns the errors of `get_all_tasks_for_workflow`: no database connection, or a failed query.
    pub async fn get_retry_stats(
        &self,
        workflow_execution_id: UniversalUuid,
    ) -> Result<RetryStats, ValidationError> {
        // This method is backend-agnostic since it processes data in memory
        let tasks = self
            .get_all_tasks_for_workflow(workflow_execution_id)
            .await?;

        let mut stats = RetryStats::default();

        for task in tasks {
            if task.attempt > 1 {
                stats.tasks_with_retries += 1;
                stats.total_retries += task.attempt - 1;
            }

            if task.attempt > stats.max_attempts_used {
                stats.max_attempts_used = task.attempt;
            }

            if task.status == "Failed" && task.attempt >= task.max_attempts {
                stats.tasks_exhausted_retries += 1;
            }
        }

        Ok(stats)
    }

    /// Gets the `Failed` tasks that have used all their attempts.
    ///
    /// # Errors
    ///
    /// Returns the errors of `get_all_tasks_for_workflow`: no database connection, or a failed query.
    pub async fn get_exhausted_retry_tasks(
        &self,
        workflow_execution_id: UniversalUuid,
    ) -> Result<Vec<TaskExecution>, ValidationError> {
        // This method is backend-agnostic since it filters in memory
        let tasks = self
            .get_all_tasks_for_workflow(workflow_execution_id)
            .await?;

        let exhausted_tasks: Vec<TaskExecution> = tasks
            .into_iter()
            .filter(|task| task.status == "Failed" && task.attempt >= task.max_attempts)
            .collect();

        Ok(exhausted_tasks)
    }
}

#[cfg(test)]
mod tests {
    use super::super::RunnerClaimResult;
    use super::*;
    use crate::dal::DAL;
    use crate::database::Database;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;

    #[cfg(feature = "sqlite")]
    async fn unique_dal() -> DAL {
        let url = format!(
            "file:recovery_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    /// Helper: create a workflow execution and return its ID.
    #[cfg(feature = "sqlite")]
    async fn create_workflow(dal: &DAL) -> UniversalUuid {
        dal.workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "recovery_workflow".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id
    }

    /// Helper: create a task with a given status, returning its ID.
    #[cfg(feature = "sqlite")]
    async fn create_task(
        dal: &DAL,
        workflow_id: UniversalUuid,
        name: &str,
        status: &str,
        attempt: i32,
        max_attempts: i32,
    ) -> UniversalUuid {
        dal.task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: workflow_id,
                task_name: name.into(),
                status: status.into(),
                attempt,
                max_attempts,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap()
            .id
    }

    /// A claim of a new runner on a `Ready` task, as the sweeper reads it when
    /// its heartbeat is stale.
    async fn claimed(dal: &DAL, task_id: UniversalUuid) -> StaleClaim {
        let runner = UniversalUuid::new_v4();
        let te = dal.task_execution();
        assert_eq!(
            te.claim_for_runner(task_id, runner).await.unwrap(),
            RunnerClaimResult::Claimed
        );
        let task = te.get_by_id(task_id).await.unwrap();
        StaleClaim {
            task_id,
            claimed_by: runner,
            heartbeat_at: task.heartbeat_at.unwrap().0,
            recovery_attempts: task.recovery_attempts,
        }
    }

    // ── reset_stale_claim ──────────────────────────────────────────

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_reset_releases_the_claim_and_counts_the_recovery() {
        let dal = unique_dal().await;
        let workflow_id = create_workflow(&dal).await;
        let te = dal.task_execution();
        let task_id = create_task(&dal, workflow_id, "recover_me", "Ready", 1, 3).await;

        for recovery in 1..=2 {
            let claim = claimed(&dal, task_id).await;
            te.mark_started(task_id).await.unwrap();
            assert!(te.reset_stale_claim(&claim).await.unwrap());

            let task = te.get_by_id(task_id).await.unwrap();
            assert_eq!(task.status, "Ready");
            assert!(task.started_at.is_none());
            assert!(task.claimed_by.is_none());
            assert!(task.heartbeat_at.is_none());
            assert_eq!(task.recovery_attempts, recovery);
            assert!(task.last_recovery_at.is_some());
        }
    }

    /// CLOACINA-T-1704: a task can end between the read of its stale claim and
    /// the write of the sweeper. A cancel of its run is an example. That end
    /// stays.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_late_write_leaves_the_end_of_a_task() {
        let dal = unique_dal().await;
        let workflow_id = create_workflow(&dal).await;
        let te = dal.task_execution();
        for end in ["Completed", "Failed", "Skipped", "Cancelled"] {
            let task_id = create_task(&dal, workflow_id, end, "Ready", 1, 3).await;
            let claim = claimed(&dal, task_id).await;
            let ended: Result<usize, diesel::result::Error> =
                crate::interact_on_backend!(dal, |conn| {
                    diesel::update(task_executions::table.find(task_id))
                        .set(task_executions::status.eq(end))
                        .execute(conn)
                });
            assert_eq!(ended.unwrap(), 1);
            assert!(!te.reset_stale_claim(&claim).await.unwrap());
            assert!(!te.abandon_stale_claim(&claim, "runner gone").await.unwrap());
            te.mark_abandoned(task_id, "runner gone").await.unwrap();
            te.mark_ready(task_id).await.unwrap();
            te.mark_started(task_id).await.unwrap();
            te.mark_completed(task_id, None).await.unwrap();
            te.mark_failed(task_id, "late", None).await.unwrap();
            te.mark_skipped(task_id, "late").await.unwrap();
            te.schedule_retry(task_id, UniversalTimestamp::now(), 2, Some("late"))
                .await
                .unwrap();

            let task = te.get_by_id(task_id).await.unwrap();
            assert_eq!(task.status, end);
            assert_eq!(task.attempt, 1, "{end}");
            assert_eq!(task.recovery_attempts, 0, "{end}");
            assert_eq!(task.error_details, None, "{end}");
        }
        let events = dal
            .execution_event()
            .list_by_workflow(workflow_id)
            .await
            .unwrap();
        let mut events: Vec<_> = events.into_iter().map(|e| e.event_type).collect();
        events.dedup();
        assert_eq!(events, ["workflow_started", "task_created"]);
    }

    // ── mark_failed: message and details (CLOACINA-T-1024) ─────────

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn mark_failed_stores_the_details_apart_from_the_message() {
        let dal = unique_dal().await;
        let workflow_id = create_workflow(&dal).await;
        let task_id = create_task(&dal, workflow_id, "py_fail", "NotStarted", 1, 1).await;

        let text = crate::error_details::with_error_details(
            "Task execution failed: ValueError: boom",
            "Traceback (most recent call last):\n  File \"t.py\", line 3, in load\nValueError: boom",
        );
        dal.task_execution()
            .mark_failed(task_id, &text, None)
            .await
            .unwrap();

        let task = dal.task_execution().get_by_id(task_id).await.unwrap();
        assert_eq!(task.status, "Failed");
        assert_eq!(
            task.last_error.as_deref(),
            Some("Task execution failed: ValueError: boom")
        );
        let details = task.error_details.expect("the traceback is kept");
        assert!(details.starts_with("Traceback (most recent call last):"));
        assert!(details.ends_with("ValueError: boom"));

        // The event holds the message only.
        let events = dal
            .execution_event()
            .list_by_workflow(workflow_id)
            .await
            .unwrap();
        let failed = events
            .iter()
            .find(|e| e.event_type == "task_failed")
            .expect("a task_failed event");
        let data = failed.event_data.as_deref().unwrap();
        assert!(data.contains("ValueError: boom"));
        assert!(!data.contains("Traceback"));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn mark_failed_with_no_details_keeps_the_column() {
        let dal = unique_dal().await;
        let workflow_id = create_workflow(&dal).await;
        let task_id = create_task(&dal, workflow_id, "plain_fail", "Ready", 1, 1).await;

        dal.task_execution()
            .mark_failed(task_id, "something broke", None)
            .await
            .unwrap();
        let task = dal.task_execution().get_by_id(task_id).await.unwrap();
        assert_eq!(task.last_error.as_deref(), Some("something broke"));
        assert_eq!(task.error_details, None);

        // A value another write put there is not lost.
        let task_id = create_task(&dal, workflow_id, "with_details", "Ready", 1, 1).await;
        crate::interact_on_backend!(&dal, |conn| {
            diesel::update(task_executions::table.find(task_id))
                .set(task_executions::error_details.eq("the details of attempt 1"))
                .execute(conn)
        })
        .unwrap();
        dal.task_execution()
            .mark_failed(task_id, "attempt 2 broke", None)
            .await
            .unwrap();
        let task = dal.task_execution().get_by_id(task_id).await.unwrap();
        assert_eq!(
            task.error_details.as_deref(),
            Some("the details of attempt 1")
        );
    }

    // ── get_retry_stats ────────────────────────────────────────────

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_retry_stats_no_retries() {
        let dal = unique_dal().await;
        let workflow_id = create_workflow(&dal).await;
        create_task(&dal, workflow_id, "t1", "Completed", 1, 3).await;
        create_task(&dal, workflow_id, "t2", "Completed", 1, 3).await;

        let stats = dal
            .task_execution()
            .get_retry_stats(workflow_id)
            .await
            .unwrap();
        assert_eq!(stats.tasks_with_retries, 0);
        assert_eq!(stats.total_retries, 0);
        assert_eq!(stats.max_attempts_used, 1);
        assert_eq!(stats.tasks_exhausted_retries, 0);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_retry_stats_with_retries() {
        let dal = unique_dal().await;
        let workflow_id = create_workflow(&dal).await;

        // Task that succeeded on attempt 1
        create_task(&dal, workflow_id, "first_try", "Completed", 1, 3).await;
        // Task that succeeded on attempt 3
        create_task(&dal, workflow_id, "third_try", "Completed", 3, 3).await;
        // Task that exhausted retries
        create_task(&dal, workflow_id, "exhausted", "Failed", 3, 3).await;

        let stats = dal
            .task_execution()
            .get_retry_stats(workflow_id)
            .await
            .unwrap();
        assert_eq!(stats.tasks_with_retries, 2); // third_try + exhausted
        assert_eq!(stats.total_retries, 4); // (3-1) + (3-1) = 4
        assert_eq!(stats.max_attempts_used, 3);
        assert_eq!(stats.tasks_exhausted_retries, 1); // exhausted
    }

    // ── get_exhausted_retry_tasks ──────────────────────────────────

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_exhausted_retry_tasks() {
        let dal = unique_dal().await;
        let workflow_id = create_workflow(&dal).await;

        create_task(&dal, workflow_id, "ok", "Completed", 1, 3).await;
        create_task(&dal, workflow_id, "still_trying", "Failed", 2, 3).await;
        let exhausted_id = create_task(&dal, workflow_id, "gave_up", "Failed", 3, 3).await;

        let exhausted = dal
            .task_execution()
            .get_exhausted_retry_tasks(workflow_id)
            .await
            .unwrap();
        assert_eq!(exhausted.len(), 1);
        assert_eq!(exhausted[0].id, exhausted_id);
        assert_eq!(exhausted[0].task_name, "gave_up");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_exhausted_retry_tasks_empty() {
        let dal = unique_dal().await;
        let workflow_id = create_workflow(&dal).await;
        create_task(&dal, workflow_id, "ok", "Completed", 1, 3).await;

        let exhausted = dal
            .task_execution()
            .get_exhausted_retry_tasks(workflow_id)
            .await
            .unwrap();
        assert!(exhausted.is_empty());
    }
}
