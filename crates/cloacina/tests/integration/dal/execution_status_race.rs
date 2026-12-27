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

//! A pause, a cancel or a resume that meets the end of the execution
//! (CLOACINA-T-1704).
//!
//! Each test holds a transaction that wrote the end of the execution and did
//! not commit. Then the late write starts and waits for it. After the commit,
//! the late write must leave the end state, and must name it.

use std::time::Duration;

use cloacina::dal::DAL;
#[cfg(feature = "sqlite")]
use cloacina::database::Database;
use cloacina::database::schema::unified::workflow_executions;
use cloacina::database::universal_types::UniversalUuid;
use cloacina::models::workflow_execution::NewWorkflowExecution;
use diesel::prelude::*;

/// Runs `test` on a SQLite file and on PostgreSQL. The SQLite fixture of the
/// other tests is in memory with a shared cache: there a second writer fails
/// at once and does not wait.
async fn on_each_database(test: impl AsyncFn(&'static str, DAL)) {
    #[cfg(feature = "sqlite")]
    {
        let folder = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", folder.path().join("race.db").display());
        let database = Database::new(&url, "", 5);
        database.run_migrations().await.unwrap();
        test("sqlite", DAL::new(database)).await;
    }
    #[cfg(feature = "postgres")]
    {
        let fixture = crate::fixtures::get_or_init_postgres_fixture().await;
        let mut guard = fixture.lock().unwrap_or_else(|e| e.into_inner());
        guard.initialize().await;
        guard.reset_database().await;
        test("postgres", DAL::new(guard.get_database())).await;
    }
}

async fn execution(dal: &DAL, status: &str) -> UniversalUuid {
    dal.workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: "status-race".to_string(),
            workflow_version: "1.0".to_string(),
            status: status.to_string(),
            context_id: None,
        })
        .await
        .unwrap()
        .id
}

async fn status_of(dal: &DAL, id: UniversalUuid) -> String {
    dal.workflow_execution().get_by_id(id).await.unwrap().status
}

async fn events_of(dal: &DAL, id: UniversalUuid) -> Vec<String> {
    dal.execution_event()
        .list_by_workflow(id)
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.event_type)
        .collect()
}

/// Runs `late` while a transaction with `end` as the status of the execution
/// is open, then commits that transaction. Returns the result of `late`.
async fn while_the_end_is_written<T>(
    dal: &DAL,
    id: UniversalUuid,
    end: &'static str,
    late: impl std::future::Future<Output = T>,
) -> T {
    let (written, is_written) = tokio::sync::oneshot::channel::<()>();
    let (commit, may_commit) = std::sync::mpsc::channel::<()>();
    let holder_dal = dal.clone();
    let holder = tokio::spawn(async move {
        let held: Result<(), diesel::result::Error> =
            cloacina::interact_on_backend!(holder_dal, |conn| {
                conn.transaction(|conn| {
                    diesel::update(workflow_executions::table.find(id))
                        .set(workflow_executions::status.eq(end))
                        .execute(conn)?;
                    written.send(()).unwrap();
                    may_commit.recv().unwrap();
                    Ok(())
                })
            });
        held.unwrap();
    });
    is_written.await.unwrap();

    let release = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        commit.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(late, release);
    holder.await.unwrap();
    result
}

#[tokio::test]
async fn a_pause_at_the_end_of_an_execution_is_refused() {
    on_each_database(async |backend, dal| {
        let id = execution(&dal, "Running").await;
        let executions = dal.workflow_execution();
        let paused =
            while_the_end_is_written(&dal, id, "Completed", executions.pause(id, None)).await;

        assert_eq!(status_of(&dal, id).await, "Completed", "[{backend}]");
        let refusal = paused.expect_err("the pause is refused").to_string();
        assert!(refusal.contains("'Completed'"), "[{backend}] {refusal}");
        assert_eq!(
            events_of(&dal, id).await,
            ["workflow_started"],
            "[{backend}]"
        );
    })
    .await;
}

#[tokio::test]
async fn a_resume_after_a_cancel_is_refused() {
    on_each_database(async |backend, dal| {
        let id = execution(&dal, "Paused").await;
        let executions = dal.workflow_execution();
        let resumed = while_the_end_is_written(&dal, id, "Cancelled", executions.resume(id)).await;

        assert_eq!(status_of(&dal, id).await, "Cancelled", "[{backend}]");
        let refusal = resumed.expect_err("the resume is refused").to_string();
        assert!(refusal.contains("'Cancelled'"), "[{backend}] {refusal}");
        assert_eq!(
            events_of(&dal, id).await,
            ["workflow_started"],
            "[{backend}]"
        );
    })
    .await;
}

#[tokio::test]
async fn a_cancel_at_the_end_of_an_execution_names_the_end() {
    on_each_database(async |backend, dal| {
        let id = execution(&dal, "Running").await;
        let executions = dal.workflow_execution();
        let outcome = while_the_end_is_written(&dal, id, "Completed", executions.cancel_run(id))
            .await
            .unwrap_or_else(|e| panic!("[{backend}] {e}"))
            .expect("the execution is there");

        assert_eq!(status_of(&dal, id).await, "Completed", "[{backend}]");
        assert!(!outcome.cancelled, "[{backend}]");
        assert_eq!(outcome.previous_status, "Completed", "[{backend}]");
        assert_eq!(
            events_of(&dal, id).await,
            ["workflow_started"],
            "[{backend}]"
        );
    })
    .await;
}

/// Each status and each late write, one after the other: a write goes over the
/// statuses it is valid for, and leaves each other status.
#[tokio::test]
async fn each_status_write_goes_over_its_own_statuses_only() {
    const ALL: [&str; 6] = [
        "Pending",
        "Running",
        "Paused",
        "Completed",
        "Failed",
        "Cancelled",
    ];
    on_each_database(async |backend, dal| {
        let executions = dal.workflow_execution();

        for from in ALL {
            let open = ["Pending", "Running", "Paused"].contains(&from);
            let after = |applies: bool, to: &'static str| if applies { to } else { from };

            let id = execution(&dal, from).await;
            let applies = ["Pending", "Running"].contains(&from);
            assert_eq!(executions.pause(id, None).await.is_ok(), applies);
            assert_eq!(status_of(&dal, id).await, after(applies, "Paused"));

            let id = execution(&dal, from).await;
            let applies = from == "Paused";
            assert_eq!(executions.resume(id).await.is_ok(), applies);
            assert_eq!(status_of(&dal, id).await, after(applies, "Running"));

            let id = execution(&dal, from).await;
            let outcome = executions.cancel_run(id).await.unwrap().unwrap();
            assert_eq!(outcome.cancelled, open);
            assert_eq!(outcome.previous_status, from);
            assert_eq!(status_of(&dal, id).await, after(open, "Cancelled"));

            // The last task of a paused execution can end while the pause
            // comes: the execution has nothing left to do, so it completes.
            let id = execution(&dal, from).await;
            executions.mark_completed(id).await.unwrap();
            assert_eq!(status_of(&dal, id).await, after(open, "Completed"));

            let id = execution(&dal, from).await;
            executions
                .mark_failed(id, "1 task(s) failed")
                .await
                .unwrap();
            assert_eq!(status_of(&dal, id).await, after(open, "Failed"));

            let id = execution(&dal, from).await;
            executions.update_status(id, "Running").await.unwrap();
            assert_eq!(
                status_of(&dal, id).await,
                after(open, "Running"),
                "[{backend}]"
            );
        }

        let unknown = UniversalUuid::new_v4();
        assert!(executions.pause(unknown, None).await.is_err());
        assert!(executions.resume(unknown).await.is_err());
    })
    .await;
}
