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

//! The executions list route (CLOACINA-T-1575): `id_prefix`, `since`,
//! `until` and `waiting`, the real `total`, and the `failed_task` and
//! `waiting_task` of each row. These tests need Postgres, like the other
//! router tests. Each one lists only its own workflow, because other tests
//! write executions in the same tenant.

use super::*;

use cloacina::database::universal_types::{UniversalTimestamp, UniversalUuid};
use cloacina::models::task_execution::NewTaskExecution;
use cloacina::models::workflow_execution::NewWorkflowExecution;
use cloacina_api_types::TaskWaitReason;

async fn list(state: &AppState, token: &str, query: &str) -> (StatusCode, serde_json::Value) {
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/tenants/public/executions?{query}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    send_request(build_router(state.clone()), request).await
}

/// The ids of the rows and the total.
async fn ids(state: &AppState, token: &str, query: &str) -> (Vec<String>, u64) {
    let (status, body) = list(state, token, query).await;
    assert_eq!(status, StatusCode::OK, "{query}: {body:?}");
    let ids = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect();
    (ids, body["total"].as_u64().expect("total"))
}

async fn execution(dal: &cloacina::dal::DAL, workflow: &str, status: &str) -> UniversalUuid {
    dal.workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: workflow.into(),
            workflow_version: "1.0".into(),
            status: status.into(),
            context_id: None,
        })
        .await
        .expect("workflow execution")
        .id
}

async fn task(dal: &cloacina::dal::DAL, run: UniversalUuid, name: &str) -> UniversalUuid {
    dal.task_execution()
        .create(NewTaskExecution {
            workflow_execution_id: run,
            task_name: name.into(),
            status: "Ready".into(),
            attempt: 1,
            max_attempts: 1,
            trigger_rules: r#"{"type":"Always"}"#.into(),
            task_configuration: "{}".into(),
        })
        .await
        .expect("task execution")
        .id
}

/// An RFC 3339 time in UTC with a `Z`, which a query string holds as it is.
fn encode(time: UniversalTimestamp) -> String {
    time.0.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

#[tokio::test]
#[serial]
async fn the_list_filters_by_id_prefix_start_time_and_waiting_and_counts_the_filter() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let wf = format!("t1575_{}", uuid::Uuid::new_v4().simple());

    let first = execution(&dal, &wf, "Completed").await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let between = UniversalTimestamp::now();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let second = execution(&dal, &wf, "Running").await;
    let third = execution(&dal, &wf, "Running").await;
    let waits = task(&dal, third, "public::embedded::t1575::load").await;
    let later = UniversalTimestamp(chrono::Utc::now() + chrono::Duration::hours(1));
    let reason = TaskWaitReason::new(TaskWaitReason::NO_AGENT, "no live agent");
    dal.task_execution()
        .defer_dispatch_because(waits, later, Some(&reason))
        .await
        .expect("defer");
    let [first, second, third] = [first, second, third].map(|id| id.0.to_string());

    // The total counts the filter, not the page.
    let all = format!("workflow={wf}");
    assert_eq!(
        ids(&state, &token, &all).await,
        (vec![third.clone(), second.clone(), first.clone()], 3)
    );
    assert_eq!(
        ids(&state, &token, &format!("{all}&limit=1")).await,
        (vec![third.clone()], 3)
    );
    assert_eq!(
        ids(&state, &token, &format!("{all}&limit=1&offset=2")).await,
        (vec![first.clone()], 3)
    );

    // By id prefix: the first characters, in either case; the whole id.
    let (found, _) = ids(&state, &token, &format!("id_prefix={}", &second[..13])).await;
    assert!(found.contains(&second), "{found:?}");
    assert_eq!(
        ids(
            &state,
            &token,
            &format!("{all}&id_prefix={}", second.to_uppercase())
        )
        .await,
        (vec![second.clone()], 1)
    );

    // By start time: since is at or after, until is before.
    assert_eq!(
        ids(&state, &token, &format!("{all}&since={}", encode(between))).await,
        (vec![third.clone(), second.clone()], 2)
    );
    assert_eq!(
        ids(&state, &token, &format!("{all}&until={}", encode(between))).await,
        (vec![first.clone()], 1)
    );

    // With a waiting task.
    assert_eq!(
        ids(
            &state,
            &token,
            &format!("{all}&status=Running&waiting=true")
        )
        .await,
        (vec![third.clone()], 1)
    );
}

#[tokio::test]
#[serial]
async fn a_row_has_its_failed_task_with_the_error_and_its_waiting_task_with_the_reason() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let wf = format!("t1575_{}", uuid::Uuid::new_v4().simple());

    let failed = execution(&dal, &wf, "Failed").await;
    let broken = task(&dal, failed, "public::embedded::t1575::load").await;
    dal.task_execution()
        .mark_failed(broken, "connection refused", None)
        .await
        .expect("mark failed");
    let running = execution(&dal, &wf, "Running").await;
    let mut waiting = Vec::new();
    for name in ["extract", "report"] {
        let id = task(&dal, running, &format!("public::embedded::t1575::{name}")).await;
        let later = UniversalTimestamp(chrono::Utc::now() + chrono::Duration::hours(1));
        let reason = TaskWaitReason::new(TaskWaitReason::NO_CAPACITY, format!("{name} waits"));
        dal.task_execution()
            .defer_dispatch_because(id, later, Some(&reason))
            .await
            .expect("defer");
        waiting.push(id);
    }

    let (status, body) = list(&state, &token, &format!("workflow={wf}")).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let rows = body["items"].as_array().unwrap();
    let row = |id: UniversalUuid| {
        rows.iter()
            .find(|r| r["id"] == id.0.to_string())
            .expect("row")
    };

    let failed_row = row(failed);
    assert_eq!(failed_row["failed_task"]["id"], broken.0.to_string());
    assert_eq!(
        failed_row["failed_task"]["task_name"],
        "public::embedded::t1575::load"
    );
    assert_eq!(
        failed_row["failed_task"]["last_error"],
        "connection refused"
    );
    assert!(failed_row["waiting_task"].is_null(), "{failed_row:?}");

    let running_row = row(running);
    assert!(running_row["failed_task"].is_null(), "{running_row:?}");
    let waiting_task = &running_row["waiting_task"];
    // The task that has waited longest: the first one put off.
    assert_eq!(waiting_task["id"], waiting[0].0.to_string());
    assert_eq!(waiting_task["wait_reason"]["code"], "no_capacity");
    assert_eq!(waiting_task["wait_reason"]["message"], "extract waits");
    assert_eq!(waiting_task["waiting_tasks"], 2);
}

#[tokio::test]
#[serial]
async fn a_bad_id_prefix_or_time_is_a_bad_request() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    for query in [
        "id_prefix=xyz",
        "id_prefix=",
        "since=yesterday",
        "until=2026-13-01T00:00:00Z",
    ] {
        let (status, body) = list(&state, &token, query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body:?}");
        assert_eq!(body["code"], "invalid_request", "{query}: {body:?}");
    }
}
