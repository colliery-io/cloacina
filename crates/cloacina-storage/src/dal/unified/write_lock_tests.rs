/*
 *  Copyright 2026 Colliery Software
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

//! Writes of the scheduler, the executor and the registry on a SQLite file while
//! a second connection writes (CLOACINA-T-1705). Each write must wait for the
//! other writer and then succeed.

use super::DAL;
use crate::database::schema::unified::{schedule_executions, workflow_executions};
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::database::{Database, WriteTransaction};
use crate::models::schedule::NewSchedule;
use crate::models::task_execution::NewTaskExecution;
use crate::models::workflow_execution::NewWorkflowExecution;
use diesel::prelude::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A database file in a folder of its own, so that a test can open a second
/// connection to it.
async fn file_database() -> (tempfile::TempDir, DAL) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("writes.db").display());
    let database = Database::new(&url, "", 5);
    database.run_migrations().await.expect("migrations");
    (dir, DAL::new(database))
}

async fn run(dal: &DAL) -> UniversalUuid {
    dal.workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: "busy".to_string(),
            workflow_version: "1".to_string(),
            status: "Running".to_string(),
            context_id: None,
        })
        .await
        .unwrap()
        .id
}

async fn tasks(dal: &DAL, run: UniversalUuid, count: usize) -> Vec<UniversalUuid> {
    let mut ids = Vec::new();
    for n in 0..count {
        let task = NewTaskExecution {
            workflow_execution_id: run,
            task_name: format!("busy::task-{n}"),
            status: "Ready".to_string(),
            attempt: 1,
            max_attempts: 3,
            trigger_rules: "{}".to_string(),
            task_configuration: "{}".to_string(),
        };
        ids.push(dal.task_execution().create(task).await.unwrap().id);
    }
    ids
}

/// A write transaction that reads first has the write lock from its start. So
/// no other connection can commit between its read and its write.
#[tokio::test]
async fn a_write_transaction_has_the_write_lock_before_its_first_read() {
    let (dir, dal) = file_database().await;
    let run_id = run(&dal).await;
    let file = dir.path().join("writes.db");
    let mut other = SqliteConnection::establish(file.to_str().unwrap()).unwrap();
    let conn = dal.database.get_sqlite_connection().await.unwrap();
    let refused = conn
        .interact(move |conn| {
            conn.write_transaction::<bool, diesel::result::Error, _>(|conn| {
                let status: String = workflow_executions::table
                    .find(run_id)
                    .select(workflow_executions::status)
                    .first(conn)?;
                // This connection has no busy timeout, so it does not wait.
                let between = diesel::update(workflow_executions::table)
                    .set(workflow_executions::status.eq("Paused"))
                    .execute(&mut other);
                diesel::update(workflow_executions::table.find(run_id))
                    .set(workflow_executions::status.eq(status))
                    .execute(conn)?;
                Ok(between.is_err())
            })
        })
        .await
        .unwrap()
        .expect("the write after the read");
    assert!(refused, "another connection wrote after the read");
}

/// Runs `write` while another connection has the write lock, and frees the lock
/// after a short time. Before, a transaction that read first did not wait: it
/// failed at once.
async fn while_another_writes<T>(dir: &tempfile::TempDir, write: impl Future<Output = T>) -> T {
    let file = dir.path().join("writes.db");
    let mut other = SqliteConnection::establish(file.to_str().unwrap()).unwrap();
    diesel::sql_query("BEGIN IMMEDIATE")
        .execute(&mut other)
        .unwrap();
    let free = async move {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        diesel::sql_query("COMMIT").execute(&mut other).unwrap();
    };
    tokio::join!(write, free).0
}

#[tokio::test]
async fn writes_of_the_scheduler_and_the_executor_wait_for_another_writer() {
    let (dir, dal) = file_database().await;
    let run_id = run(&dal).await;
    let ids = tasks(&dal, run_id, 8).await;
    let task = dal.task_execution();
    let later = UniversalTimestamp::now();

    let mut failed = Vec::new();
    macro_rules! waits {
        ($name:literal, $write:expr) => {
            if let Err(e) = while_another_writes(&dir, $write).await {
                failed.push(format!("{}: {e}", $name));
            }
        };
    }
    waits!("mark_ready", task.mark_ready(ids[0]));
    waits!("mark_completed", task.mark_completed(ids[1], None));
    waits!("mark_failed", task.mark_failed(ids[2], "no", None));
    waits!("mark_skipped", task.mark_skipped(ids[3], "no"));
    waits!(
        "set_sub_status",
        task.set_sub_status(ids[4], Some("Deferred"))
    );
    waits!(
        "schedule_retry",
        task.schedule_retry(ids[5], later, 2, Some("no"))
    );
    waits!("defer_dispatch", task.defer_dispatch(ids[6], later));
    waits!(
        "defer_dispatch_after_start",
        task.defer_dispatch_after_start(ids[7], UniversalUuid::new_v4(), later, None)
    );
    assert!(
        failed.is_empty(),
        "writes that failed:\n{}",
        failed.join("\n")
    );
}

/// The cancel after the revoke of a signing key. The caller logs a failure and
/// does not try again, so a failed cancel leaves the runs of the package at work.
#[tokio::test]
async fn the_cancel_of_the_runs_of_a_package_waits_for_another_writer() {
    let (dir, dal) = file_database().await;
    let run_id = run(&dal).await;
    let runs = dal.workflow_execution();
    let cancelled = while_another_writes(
        &dir,
        runs.cancel_package_runs("busy-package", "1", Some("busy"), "the key is revoked"),
    )
    .await
    .expect("the cancel waits");
    assert_eq!(cancelled, 1);
    assert_eq!(runs.get_by_id(run_id).await.unwrap().status, "Cancelled");
}

/// The delete of a schedule lets other writers in: it deletes the links to the
/// older runs in pages. Before, one statement deleted all of them, and it held
/// the only writer for its full time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_delete_of_a_schedule_with_many_runs_lets_other_writers_in() {
    const LINKS: usize = 5_500;
    let (_dir, dal) = file_database().await;
    let schedule = dal
        .schedule()
        .create(NewSchedule::cron(
            "busy",
            "0 2 * * *",
            UniversalTimestamp::now(),
        ))
        .await
        .unwrap();
    let conn = dal.database.get_sqlite_connection().await.unwrap();
    let schedule_id = schedule.id;
    conn.interact(move |conn| {
        diesel::sql_query(format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {LINKS}) \
             INSERT INTO schedule_executions \
                 (id, schedule_id, scheduled_time, started_at, created_at, updated_at) \
             SELECT randomblob(16), $1, t, t, t, t FROM ( \
                 SELECT strftime('%Y-%m-%dT%H:%M:%f+00:00', '2026-01-01', '+' || i || ' seconds') \
                 AS t FROM n)"
        ))
        .bind::<crate::database::universal_types::DbUuid, _>(schedule_id)
        .execute(conn)
    })
    .await
    .unwrap()
    .unwrap();

    // The links that another connection sees between its own writes.
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (dal, stop) = (dal.clone(), stop.clone());
        tokio::spawn(async move {
            let mut seen = std::collections::BTreeSet::new();
            while !stop.load(Ordering::SeqCst) {
                let left: i64 = conn
                    .interact(|conn| {
                        diesel::sql_query("UPDATE workflow_executions SET updated_at = updated_at")
                            .execute(conn)?;
                        schedule_executions::table.count().get_result(conn)
                    })
                    .await
                    .unwrap()
                    .expect("the write of the other connection");
                seen.insert(left);
            }
            drop(dal);
            seen
        })
    };
    dal.schedule().delete(schedule.id).await.unwrap();
    stop.store(true, Ordering::SeqCst);
    let seen = watcher.await.unwrap();

    let between = seen
        .iter()
        .filter(|left| **left > 0 && **left < LINKS as i64)
        .count();
    assert!(
        between > 0,
        "no write came in while the delete ran; the links left at each write: {seen:?}"
    );
    assert!(dal.schedule().get_by_id(schedule.id).await.is_err());
}
