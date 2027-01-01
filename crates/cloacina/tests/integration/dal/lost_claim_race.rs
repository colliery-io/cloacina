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

//! A write to a task by a runner that lost its claim, and by the stale claim
//! sweeper when the claim is not stale any more (CLOACINA-T-1710). Each one
//! must leave the task of the runner that holds the claim.

use std::sync::Arc;
use std::time::Duration;

use cloacina::dal::DAL;
use cloacina::dal::unified::task_execution::{RunnerClaimResult, StaleClaim};
use cloacina::database::universal_types::{UniversalTimestamp, UniversalUuid};
use cloacina::execution_planner::stale_claim_sweeper::{
    StaleClaimSweeper, StaleClaimSweeperConfig,
};
use cloacina::models::task_execution::{NewTaskExecution, TaskExecution};
use cloacina::models::workflow_execution::NewWorkflowExecution;

use diesel::prelude::*;

use super::execution_status_race::{on_each_database, while_held};

const STALE: Duration = Duration::from_millis(300);

/// Another runner has the claim: the id of the task stands for its id. The
/// statement is the same on SQLite and on PostgreSQL.
const TAKE_THE_CLAIM: &[&str] = &["UPDATE task_executions SET claimed_by = id"];

async fn task(dal: &DAL) -> UniversalUuid {
    let execution = dal
        .workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: "lost-claim".to_string(),
            workflow_version: "1.0".to_string(),
            status: "Running".to_string(),
            context_id: None,
        })
        .await
        .unwrap();
    dal.task_execution()
        .create(NewTaskExecution {
            workflow_execution_id: execution.id,
            task_name: "work".to_string(),
            status: "Ready".to_string(),
            attempt: 1,
            max_attempts: 3,
            trigger_rules: r#"{"type":"Always"}"#.to_string(),
            task_configuration: "{}".to_string(),
        })
        .await
        .unwrap()
        .id
}

/// A new runner claims the task and starts it.
async fn start(dal: &DAL, task: UniversalUuid) -> UniversalUuid {
    let runner = UniversalUuid::new_v4();
    let claimed = dal.task_execution().claim_for_runner(task, runner).await;
    assert_eq!(claimed.unwrap(), RunnerClaimResult::Claimed);
    dal.task_execution().mark_started(task).await.unwrap();
    runner
}

/// The claim of the task, as a sweep reads it when its heartbeat is stale.
async fn stale_claim(dal: &DAL) -> StaleClaim {
    tokio::time::sleep(Duration::from_millis(5)).await;
    dal.task_execution()
        .find_stale_claims(Duration::ZERO)
        .await
        .unwrap()
        .remove(0)
}

/// A sweeper for which a heartbeat of [`STALE`] ago is stale.
fn sweeper(dal: &DAL) -> StaleClaimSweeper {
    let config = StaleClaimSweeperConfig {
        stale_threshold: STALE,
        ..StaleClaimSweeperConfig::default()
    };
    let (_shutdown, shutdown_rx) = tokio::sync::watch::channel(false);
    StaleClaimSweeper::new(Arc::new(dal.clone()), config, shutdown_rx)
}

async fn run_sql(dal: &DAL, statement: &'static str) {
    let done: Result<usize, diesel::result::Error> =
        cloacina::interact_on_backend!(dal, |conn| diesel::sql_query(statement).execute(conn));
    done.unwrap();
}

async fn row(dal: &DAL, task: UniversalUuid) -> TaskExecution {
    dal.task_execution().get_by_id(task).await.unwrap()
}

/// The task runs on the runner that holds the claim, in its first attempt.
fn assert_untouched(backend: &str, row: &TaskExecution, holder: UniversalUuid) {
    assert_eq!(row.claimed_by, Some(holder), "[{backend}]");
    assert_eq!(row.status, "Running", "[{backend}]");
    assert!(row.started_at.is_some(), "[{backend}]");
    assert_eq!(row.attempt, 1, "[{backend}]");
    assert_eq!(row.recovery_attempts, 0, "[{backend}]");
}

#[tokio::test]
async fn a_retry_that_meets_the_loss_of_the_claim_changes_nothing() {
    on_each_database(async |backend, dal| {
        let id = task(&dal).await;
        let runner = start(&dal, id).await;
        let tasks = dal.task_execution();
        let retry =
            tasks.schedule_retry_by(id, UniversalTimestamp::now(), 2, Some("late"), Some(runner));
        let scheduled = while_held(&dal, TAKE_THE_CLAIM, retry).await;

        assert!(!scheduled.unwrap(), "[{backend}]");
        assert_untouched(backend, &row(&dal, id).await, id);
        assert!(
            tasks.attempt_errors(id).await.unwrap().is_empty(),
            "[{backend}]"
        );
    })
    .await;
}

/// The holder gets its retry, and so does a caller that does not claim.
#[tokio::test]
async fn a_retry_by_the_holder_or_with_no_runner_is_scheduled() {
    on_each_database(async |backend, dal| {
        for with_runner in [true, false] {
            let id = task(&dal).await;
            let runner = start(&dal, id).await;
            let scheduled = dal
                .task_execution()
                .schedule_retry_by(
                    id,
                    UniversalTimestamp::now(),
                    2,
                    Some("first"),
                    with_runner.then_some(runner),
                )
                .await;

            assert!(scheduled.unwrap(), "[{backend}] {with_runner}");
            let row = row(&dal, id).await;
            assert_eq!(row.status, "Ready", "[{backend}] {with_runner}");
            assert_eq!(row.attempt, 2, "[{backend}] {with_runner}");
        }
    })
    .await;
}

/// The heartbeat of a runner that was slow comes between the read of the
/// sweep and its write. The task goes on, on that runner.
#[tokio::test]
async fn a_sweep_that_meets_a_heartbeat_leaves_the_task() {
    on_each_database(async |backend, dal| {
        let id = task(&dal).await;
        let runner = start(&dal, id).await;
        let sweeper = sweeper(&dal);
        tokio::time::sleep(STALE * 2).await;
        // A later time than each time that the sweep read.
        const HEARTBEAT: &[&str] =
            &["UPDATE task_executions SET heartbeat_at = '2999-01-01T00:00:00+00:00'"];
        while_held(&dal, HEARTBEAT, sweeper.sweep()).await;

        assert_untouched(backend, &row(&dal, id).await, runner);
    })
    .await;
}

/// The claim moves to another runner after the sweep read it: neither write of
/// the sweeper touches the task of that runner.
#[tokio::test]
async fn a_recovery_that_meets_a_new_claim_changes_nothing() {
    on_each_database(async |backend, dal| {
        let id = task(&dal).await;
        start(&dal, id).await;
        let claim = stale_claim(&dal).await;
        let tasks = dal.task_execution();

        let reset = while_held(&dal, TAKE_THE_CLAIM, tasks.reset_stale_claim(&claim)).await;
        assert!(!reset.unwrap(), "[{backend}]");
        let abandoned = tasks.abandon_stale_claim(&claim, "runner gone").await;
        assert!(!abandoned.unwrap(), "[{backend}]");
        assert_untouched(backend, &row(&dal, id).await, id);
    })
    .await;
}

/// The write that sets the task back fails, as it does when the server stops
/// there. The claim stays, so the next sweep recovers the task. With the
/// release in a transaction of its own, the task stayed `Running` with no
/// claim, and no sweep found it again.
#[tokio::test]
async fn a_recovery_that_fails_leaves_the_claim_for_the_next_sweep() {
    on_each_database(async |backend, dal| {
        let (refuse, allow) = match backend {
            "sqlite" => (
                "CREATE TRIGGER t1710 BEFORE UPDATE OF recovery_attempts ON task_executions \
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
                "DROP TRIGGER t1710",
            ),
            _ => (
                "ALTER TABLE task_executions ADD CONSTRAINT t1710 CHECK (recovery_attempts = 0)",
                "ALTER TABLE task_executions DROP CONSTRAINT t1710",
            ),
        };
        let id = task(&dal).await;
        let runner = start(&dal, id).await;
        let sweeper = sweeper(&dal);
        tokio::time::sleep(STALE * 2).await;

        run_sql(&dal, refuse).await;
        sweeper.sweep().await;
        run_sql(&dal, allow).await;
        assert_untouched(backend, &row(&dal, id).await, runner);

        sweeper.sweep().await;
        let row = row(&dal, id).await;
        assert_eq!(row.status, "Ready", "[{backend}]");
        assert_eq!(row.claimed_by, None, "[{backend}]");
        assert_eq!(row.recovery_attempts, 1, "[{backend}]");
    })
    .await;
}

/// CLOACINA-T-1770. The write of the end of a task failed, so the task is still
/// `Running`. Its runner releases nothing, and the sweeper recovers the task.
/// Before the fix the release left it `Running` with no claim, for ever.
#[tokio::test]
async fn a_release_of_a_running_task_leaves_it_to_the_sweeper() {
    on_each_database(async |backend, dal| {
        let id = task(&dal).await;
        let runner = start(&dal, id).await;
        let tasks = dal.task_execution();
        assert!(
            !tasks.release_runner_claim(id, runner).await.unwrap(),
            "[{backend}]"
        );
        assert_untouched(backend, &row(&dal, id).await, runner);

        let sweeper = sweeper(&dal);
        tokio::time::sleep(STALE * 2).await;
        sweeper.sweep().await;
        let row = row(&dal, id).await;
        assert_eq!(row.status, "Ready", "[{backend}]");
        assert_eq!(row.claimed_by, None, "[{backend}]");
        assert_eq!(row.recovery_attempts, 1, "[{backend}]");
    })
    .await;
}

/// CLOACINA-T-1770. A runner that lost its claim before the start does not
/// set the task to `Running`: the row would have no claim, or the claim of
/// another runner.
#[tokio::test]
async fn a_runner_without_the_claim_does_not_start_the_task() {
    on_each_database(async |backend, dal| {
        let id = task(&dal).await;
        let tasks = dal.task_execution();
        let lost = UniversalUuid::new_v4();
        tasks.mark_started_by(id, Some(lost)).await.unwrap();
        let unclaimed = row(&dal, id).await;
        assert_eq!(unclaimed.status, "Ready", "[{backend}]");
        assert!(unclaimed.started_at.is_none(), "[{backend}]");

        let holder = UniversalUuid::new_v4();
        tasks.claim_for_runner(id, holder).await.unwrap();
        tasks.mark_started_by(id, Some(lost)).await.unwrap();
        assert_eq!(row(&dal, id).await.status, "Ready", "[{backend}]");
        tasks.mark_started_by(id, Some(holder)).await.unwrap();
        assert_untouched(backend, &row(&dal, id).await, holder);
    })
    .await;
}

/// CLOACINA-T-1770. An earlier version left a task `Running` with no claim. The
/// sweeper ends it, and does not run it again. It leaves a younger row, and a
/// row with a claim.
#[tokio::test]
async fn the_sweeper_ends_an_old_running_task_with_no_claim() {
    on_each_database(async |backend, dal| {
        const NO_CLAIM: &str = "UPDATE task_executions SET claimed_by = NULL, heartbeat_at = NULL";
        const LONG_AGO: &str =
            "UPDATE task_executions SET updated_at = '2020-01-01T00:00:00+00:00'";
        let old = task(&dal).await;
        start(&dal, old).await;
        run_sql(&dal, NO_CLAIM).await;
        run_sql(&dal, LONG_AGO).await;
        let young = task(&dal).await;
        start(&dal, young).await;
        run_sql(&dal, NO_CLAIM).await;

        let sweeper = sweeper(&dal);
        tokio::time::sleep(STALE * 2).await;
        let claimed = task(&dal).await;
        let runner = start(&dal, claimed).await;
        const HEARTBEAT: &str = "UPDATE task_executions \
            SET heartbeat_at = '2999-01-01T00:00:00+00:00' WHERE claimed_by IS NOT NULL";
        run_sql(&dal, HEARTBEAT).await;
        sweeper.sweep().await;

        let ended = row(&dal, old).await;
        assert_eq!(ended.status, "Failed", "[{backend}]");
        assert!(ended.completed_at.is_some(), "[{backend}]");
        assert_eq!(ended.recovery_attempts, 0, "[{backend}]");
        let error = ended.error_details.unwrap();
        assert!(
            error.starts_with("ABANDONED: running with no claim"),
            "[{backend}] {error}"
        );
        let events = dal
            .execution_event()
            .list_by_workflow(ended.workflow_execution_id)
            .await
            .unwrap();
        assert!(
            events.iter().any(|e| e.event_type == "task_abandoned"),
            "[{backend}]"
        );
        let young = row(&dal, young).await;
        assert_eq!(young.status, "Running", "[{backend}]");
        assert_eq!(young.claimed_by, None, "[{backend}]");
        assert_untouched(backend, &row(&dal, claimed).await, runner);
    })
    .await;
}

/// CLOACINA-T-1770. A person can cancel a run whose task is `Running` with no
/// claim. The sweeper leaves the cancelled task.
#[tokio::test]
async fn a_cancel_ends_a_running_task_with_no_claim() {
    on_each_database(async |backend, dal| {
        const UNCLAIMED_LONG_AGO: &str = "UPDATE task_executions SET claimed_by = NULL, \
            heartbeat_at = NULL, updated_at = '2020-01-01T00:00:00+00:00'";
        let id = task(&dal).await;
        start(&dal, id).await;
        run_sql(&dal, UNCLAIMED_LONG_AGO).await;
        let run = row(&dal, id).await.workflow_execution_id;
        dal.workflow_execution().cancel(run).await.unwrap();
        run_sql(&dal, UNCLAIMED_LONG_AGO).await;

        let sweeper = sweeper(&dal);
        tokio::time::sleep(STALE * 2).await;
        sweeper.sweep().await;
        assert_eq!(row(&dal, id).await.status, "Cancelled", "[{backend}]");
        let run = dal.workflow_execution().get_by_id(run).await.unwrap();
        assert_eq!(run.status, "Cancelled", "[{backend}]");
    })
    .await;
}
