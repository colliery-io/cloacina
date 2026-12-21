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

//! The tasks route gives the tasks of an execution in the byte order of the
//! task name, the order SQLite gives too (CLOACINA-T-1579). These tests need
//! Postgres, like the other router tests.

use super::*;

use cloacina::models::task_execution::NewTaskExecution;
use cloacina::models::workflow_execution::NewWorkflowExecution;

/// Tasks made out of order, with a capital that a case-blind collation would
/// sort after "a", come back in byte order.
#[tokio::test]
#[serial]
async fn the_tasks_route_gives_the_tasks_in_task_name_order() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let workflow = format!("t1579_{}", uuid::Uuid::new_v4().simple());
    let wf = dal
        .workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: workflow.clone(),
            workflow_version: "1.0".into(),
            status: "Running".into(),
            context_id: None,
        })
        .await
        .expect("workflow execution")
        .id;
    for name in ["load", "Zip", "extract", "a_first"] {
        dal.task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: wf,
                task_name: format!("public::embedded::{workflow}::{name}"),
                // Ended, so the test's runner leaves it alone.
                status: "Completed".into(),
                attempt: 1,
                max_attempts: 1,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .expect("task execution");
    }

    let request = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/tenants/public/executions/{}/tasks", wf.0))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), request).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let names: Vec<&str> = body["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .map(|t| {
            t["task_name"]
                .as_str()
                .unwrap()
                .rsplit("::")
                .next()
                .unwrap()
        })
        .collect();
    assert_eq!(
        names,
        ["Zip", "a_first", "extract", "load"],
        "body: {body:?}"
    );
}
