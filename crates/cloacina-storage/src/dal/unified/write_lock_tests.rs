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

//! Writes of the scheduler and the executor on a SQLite file while a second
//! connection writes with no pause (CLOACINA-T-1705). Each write must wait
//! for the other writer and then succeed.

use super::DAL;
use crate::database::schema::unified::{schedule_executions, workflow_executions};
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::database::{Database, WriteTransaction};
use crate::error::ValidationError;
use crate::models::schedule::NewSchedule;
use crate::models::task_execution::NewTaskExecution;
use crate::models::workflow_execution::NewWorkflowExecution;
use diesel::prelude::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// How many times each write runs.
const ROUNDS: usize = 60;

/// A database file, as a runner has it. The connections of a database in
/// memory share one cache and lock by table.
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

async fn tasks(dal: &DAL, run: UniversalUuid) -> Vec<UniversalUuid> {
    let mut ids = Vec::new();
    for n in 0..ROUNDS {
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

/// Runs `write` for each id, and gives a line when one or more failed.
async fn count_failures<T>(
    name: &str,
    ids: &[UniversalUuid],
    write: impl AsyncFn(UniversalUuid) -> Result<T, ValidationError>,
) -> Option<String> {
    let mut errors = Vec::new();
    for id in ids {
        if let Err(e) = write(*id).await {
            errors.push(e.to_string());
        }
    }
    let first = errors.first()?;
    Some(format!(
        "{name}: {} of {}: {first}",
        errors.len(),
        ids.len()
    ))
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_of_the_scheduler_and_the_executor_wait_for_another_writer() {
    let (_dir, dal) = file_database().await;
    let run_id = run(&dal).await;
    let mut lists = Vec::new();
    for _ in 0..7 {
        lists.push(tasks(&dal, run_id).await);
    }

    // The writer has a thread and a connection of its own, and starts the next
    // write soon after each commit.
    let stop = Arc::new(AtomicBool::new(false));
    let (started, writes) = tokio::sync::oneshot::channel();
    let writer = {
        let (dal, stop) = (dal.clone(), stop.clone());
        tokio::spawn(async move {
            let conn = dal.database.get_sqlite_connection().await.unwrap();
            conn.interact(move |conn| {
                let mut started = Some(started);
                while !stop.load(Ordering::SeqCst) {
                    diesel::sql_query("UPDATE workflow_executions SET updated_at = updated_at")
                        .execute(conn)
                        .expect("the write of the other connection");
                    if let Some(started) = started.take() {
                        let _ = started.send(());
                    }
                    std::thread::sleep(std::time::Duration::from_micros(100));
                }
            })
            .await
            .unwrap();
        })
    };
    writes.await.unwrap();

    let task = dal.task_execution();
    let later = UniversalTimestamp::now();
    let failed = [
        count_failures("mark_ready", &lists[0], async |id| {
            task.mark_ready(id).await
        })
        .await,
        count_failures("mark_completed", &lists[1], async |id| {
            task.mark_completed(id, None).await
        })
        .await,
        count_failures("mark_failed", &lists[2], async |id| {
            task.mark_failed(id, "no", None).await
        })
        .await,
        count_failures("mark_skipped", &lists[3], async |id| {
            task.mark_skipped(id, "no").await
        })
        .await,
        count_failures("set_sub_status", &lists[4], async |id| {
            task.set_sub_status(id, Some("Deferred")).await
        })
        .await,
        count_failures("schedule_retry", &lists[5], async |id| {
            task.schedule_retry(id, later, 2, Some("no")).await
        })
        .await,
        count_failures("defer_dispatch", &lists[6], async |id| {
            task.defer_dispatch(id, later).await
        })
        .await,
        count_failures("cancel_package_runs", &lists[0], async |_| {
            dal.workflow_execution()
                .cancel_package_runs("busy", "1", Some("another"), "no")
                .await
        })
        .await,
    ];
    stop.store(true, Ordering::SeqCst);
    writer.await.unwrap();

    let failed: Vec<String> = failed.into_iter().flatten().collect();
    assert!(
        failed.is_empty(),
        "writes that failed:\n{}",
        failed.join("\n")
    );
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
