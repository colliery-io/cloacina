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

//! CLOACINA-T-1782: what the first start of 0.16.0 does with the packages that
//! 0.15.0 stored. Such a version is a built version whose catalog entry the
//! test removed. SQLite, in memory.

use diesel::connection::SimpleConnection as _;

use super::super::pass_loads::tests::Server;
use crate::UniversalUuid;
use crate::dal::DAL;
use crate::models::workflow_execution::{NewWorkflowExecution, WorkflowExecutionRecord};
use crate::registry::traits::WorkflowRegistry as _;

const REASON: &str = "from a release before 0.16.0. Cloacina does not run it";

async fn sql(server: &Server, statements: &'static str) {
    let conn = server.db.get_sqlite_connection().await.unwrap();
    conn.interact(move |conn| conn.batch_execute(statements))
        .await
        .unwrap()
        .unwrap();
}

/// Makes each stored version one of 0.15.0.
async fn forget_the_catalog(server: &Server) {
    sql(
        server,
        "DELETE FROM catalog_versions; DELETE FROM catalog_packages;",
    )
    .await;
}

/// A run of `workflow`, with a pin to a version of it when `pin` names one.
async fn run(
    server: &Server,
    workflow: &str,
    status: &str,
    pin: Option<(uuid::Uuid, &str)>,
) -> UniversalUuid {
    let dal = DAL::new(server.db.clone());
    let id = dal
        .workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: workflow.to_string(),
            workflow_version: "1".to_string(),
            status: status.to_string(),
            context_id: None,
        })
        .await
        .unwrap()
        .id;
    if let Some((package, version)) = pin {
        dal.workflow_packages()
            .pin_execution_to_version(id, workflow, UniversalUuid(package), version)
            .await
            .unwrap();
    }
    id
}

async fn read(server: &Server, id: UniversalUuid) -> WorkflowExecutionRecord {
    let dal = DAL::new(server.db.clone());
    dal.workflow_execution().get_by_id(id).await.unwrap()
}

/// The first start loads no version of 0.15.0. Each open execution of it ends
/// `Cancelled` with the cause, and each package row stays.
#[tokio::test]
async fn the_first_start_ends_the_executions_of_the_old_versions() {
    let mut server = Server::start().await;
    server.publish("jobs", "1.0.0", &[]).await;
    server.publish("jobs", "2.0.0", &[]).await;
    server.pass().await;
    let rows = async |server: &Server| {
        let registry = Server::registry(&server.db);
        registry.list_package_versions("jobs").await.unwrap()
    };
    let (old, active) = {
        let rows = rows(&server).await;
        let id = |version: &str| rows.iter().find(|row| row.version == version).unwrap().id;
        (id("1.0.0"), id("2.0.0"))
    };
    forget_the_catalog(&server).await;
    server.publish("other", "1.0.0", &[]).await;

    let on_replaced = run(&server, "jobs", "Running", Some((old, "1.0.0"))).await;
    let on_active = run(&server, "jobs", "Running", Some((active, "2.0.0"))).await;
    let paused = run(&server, "jobs", "Paused", None).await;
    let pending = run(&server, "jobs", "Pending", None).await;
    let ended = run(&server, "jobs", "Completed", Some((old, "1.0.0"))).await;
    let of_other = run(&server, "other", "Running", None).await;

    server.restart();
    let result = server.pass().await;
    assert_eq!(server.in_service().await, ["other 1.0.0"]);
    assert_eq!(result.packages_failed.len(), 1);
    assert!(result.packages_failed[0].1.contains(REASON), "{result:?}");

    for (id, version) in [
        (on_replaced, "1.0.0"),
        (on_active, "2.0.0"),
        (paused, "2.0.0"),
        (pending, "2.0.0"),
    ] {
        let run = read(&server, id).await;
        assert_eq!(run.status, "Cancelled", "{version}");
        assert_eq!(
            run.error_details.unwrap(),
            format!(
                "cancelled: jobs v{version} is {REASON}, and does not take this version number \
                 again. Set a new version number in package.toml, pack the package again and \
                 publish it."
            )
        );
    }
    assert_eq!(read(&server, ended).await.status, "Completed");
    assert_eq!(read(&server, of_other).await.status, "Running");

    // The registry keeps the two versions, and gives the cause to a caller.
    let registry = Server::registry(&server.db);
    assert_eq!(rows(&server).await.len(), 2);
    let cause = registry.load_error_of_workflow("jobs").await.unwrap();
    assert!(cause.unwrap().contains("jobs v2.0.0 is from"));
    for version in ["1.0.0", "2.0.0"] {
        assert!(registry.get_workflow("jobs", version).await.is_ok());
    }

    // A published version with a new number takes the place of the old one.
    server.publish("jobs", "3.0.0", &[]).await;
    server.pass().await;
    assert_eq!(server.in_service().await, ["jobs 3.0.0", "other 1.0.0"]);
}

/// A version with no metadata document has the same end: the server does not
/// wait for the compiler to describe it.
#[tokio::test]
async fn an_old_version_with_no_document_does_not_wait_for_one() {
    let mut server = Server::start().await;
    server.publish("jobs", "1.0.0", &[]).await;
    forget_the_catalog(&server).await;
    sql(
        &server,
        "UPDATE workflow_packages \
         SET metadata_document = NULL, metadata_document_version = NULL;",
    )
    .await;
    let open = run(&server, "jobs", "Running", None).await;

    server.restart();
    server.pass().await;
    assert_eq!(read(&server, open).await.status, "Cancelled");
    let registry = Server::registry(&server.db);
    let cause = registry.load_error_of_workflow("jobs").await.unwrap();
    assert!(cause.unwrap().contains(REASON));
}

/// After a cancel that fails, the next load does it again.
#[tokio::test]
async fn a_cancel_that_failed_is_done_at_a_later_pass() {
    let mut server = Server::start().await;
    server.publish("jobs", "1.0.0", &[]).await;
    forget_the_catalog(&server).await;
    let open = run(&server, "jobs", "Running", None).await;
    sql(
        &server,
        "CREATE TRIGGER refuse BEFORE UPDATE ON workflow_executions \
         WHEN NEW.status = 'Cancelled' \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
    )
    .await;
    server.restart();
    server.pass().await;
    assert_eq!(read(&server, open).await.status, "Running");

    sql(&server, "DROP TRIGGER refuse;").await;
    server.reconciler.make_failed_loads_due().await;
    server.pass().await;
    assert_eq!(read(&server, open).await.status, "Cancelled");
}

/// The first load of a new version fails. The version of 0.15.0 was in service
/// before it, and the server does not go back to it.
#[tokio::test]
async fn a_failed_new_version_does_not_go_back_to_an_old_one() {
    let mut server = Server::start().await;
    server.publish("jobs", "1.0.0", &[]).await;
    server.pass().await;
    forget_the_catalog(&server).await;
    server.restart();
    server.publish("jobs", "2.0.0", &["nobody"]).await;
    server.pass().await;

    assert!(server.in_service().await.is_empty());
    let registry = Server::registry(&server.db);
    let active = registry.list_workflows().await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].version, "2.0.0");
    let cause = registry.load_error_of_workflow("jobs").await.unwrap();
    assert!(cause.unwrap().contains("nobody"));
}
