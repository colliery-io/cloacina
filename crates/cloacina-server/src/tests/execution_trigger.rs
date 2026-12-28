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

//! The execution detail names the schedule that started the execution
//! (CLOACINA-T-1568). These tests need Postgres, like the other router tests.
//!
//! The tests write the rows as the schedulers do. First a schedule execution
//! row with no link. Then the link to the workflow execution at the handoff.

use super::*;

use cloacina::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};
use cloacina::models::schedule::{NewSchedule, NewScheduleExecution, Schedule};
use cloacina::models::workflow_execution::NewWorkflowExecution;

async fn detail_of(state: &AppState, token: &str, id: UniversalUuid) -> serde_json::Value {
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/tenants/public/executions/{}", id.0))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), request).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    body
}

async fn execution_of(dal: &cloacina::dal::DAL, workflow: &str) -> UniversalUuid {
    dal.workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: workflow.into(),
            workflow_version: "1.0".into(),
            status: "Completed".into(),
            context_id: None,
        })
        .await
        .expect("workflow execution")
        .id
}

/// A schedule that no scheduler of the test server fires: `enabled` is false.
async fn schedule_of(dal: &cloacina::dal::DAL, mut new: NewSchedule) -> Schedule {
    new.enabled = Some(UniversalBool::new(false));
    dal.schedule().create(new).await.expect("schedule")
}

/// The rows of one fire of `schedule` that started `execution`.
async fn fire(dal: &cloacina::dal::DAL, schedule: &Schedule, execution: UniversalUuid) {
    dal.schedule_execution()
        .create(NewScheduleExecution {
            schedule_id: schedule.id,
            workflow_execution_id: Some(execution),
            scheduled_time: schedule
                .cron_expression
                .is_some()
                .then(UniversalTimestamp::now),
            claimed_at: None,
            context_hash: None,
        })
        .await
        .expect("schedule execution");
}

/// A workflow has a cron schedule and a trigger. Each execution names the one
/// that started it. A manual execution of the same workflow names none.
#[tokio::test]
#[serial]
async fn the_execution_detail_names_the_schedule_that_started_it() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let workflow = format!("t1568_{unique}");
    let trigger_name = format!("t1568_on_file_{unique}");

    let cron = schedule_of(
        &dal,
        NewSchedule::cron(&workflow, "0 2 * * *", UniversalTimestamp::now()),
    )
    .await;
    let trigger = schedule_of(
        &dal,
        NewSchedule::trigger(
            &trigger_name,
            &workflow,
            std::time::Duration::from_secs(3600),
        ),
    )
    .await;

    // A cron schedule can have the name of its trigger.
    assert!(
        dal.schedule()
            .name_cron_schedule(cron.id, &format!("nightly_{unique}"))
            .await
            .expect("name")
    );

    let by_trigger = execution_of(&dal, &workflow).await;
    fire(&dal, &trigger, by_trigger).await;
    let by_cron = execution_of(&dal, &workflow).await;
    fire(&dal, &cron, by_cron).await;
    // As the execute route does.
    let manual = execution_of(&dal, &workflow).await;
    dal.workflow_execution()
        .set_trigger_origin(manual, "manual")
        .await
        .expect("origin");
    // Started from code: no origin and no schedule.
    let from_code = execution_of(&dal, &workflow).await;

    let body = detail_of(&state, &token, by_trigger).await;
    assert_eq!(
        body["trigger"],
        serde_json::json!({
            "id": trigger.id.0.to_string(),
            "schedule_type": "trigger",
            "workflow_name": workflow,
            "cron_expression": null,
            "trigger_name": trigger_name,
        }),
        "body: {body:?}"
    );
    assert!(body["trigger_origin"].is_null(), "body: {body:?}");

    let body = detail_of(&state, &token, by_cron).await;
    assert_eq!(
        body["trigger"],
        serde_json::json!({
            "id": cron.id.0.to_string(),
            "schedule_type": "cron",
            "workflow_name": workflow,
            "cron_expression": "0 2 * * *",
            "trigger_name": format!("nightly_{unique}"),
        }),
        "body: {body:?}"
    );
    assert!(body["trigger_origin"].is_null(), "body: {body:?}");

    let body = detail_of(&state, &token, manual).await;
    assert!(body["trigger"].is_null(), "body: {body:?}");
    assert_eq!(body["trigger_origin"], "manual", "body: {body:?}");

    let body = detail_of(&state, &token, from_code).await;
    assert!(body["trigger"].is_null(), "body: {body:?}");
    assert!(body["trigger_origin"].is_null(), "body: {body:?}");

    // CLOACINA-T-1612: each row of the executions list names the schedule too.
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/tenants/public/executions?workflow={workflow}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, list) = send_request(build_router(state.clone()), request).await;
    assert_eq!(status, StatusCode::OK, "body: {list:?}");
    let row = |id: UniversalUuid| {
        list["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|row| row["id"] == id.0.to_string())
            .unwrap_or_else(|| panic!("no row of {}: {list:?}", id.0))
            .clone()
    };
    assert_eq!(
        row(by_trigger)["trigger"],
        serde_json::json!({
            "id": trigger.id.0.to_string(),
            "schedule_type": "trigger",
            "workflow_name": workflow,
            "cron_expression": null,
            "trigger_name": trigger_name,
        })
    );
    assert_eq!(
        row(by_cron)["trigger"],
        serde_json::json!({
            "id": cron.id.0.to_string(),
            "schedule_type": "cron",
            "workflow_name": workflow,
            "cron_expression": "0 2 * * *",
            "trigger_name": format!("nightly_{unique}"),
        })
    );
    assert!(row(manual)["trigger"].is_null());
    assert_eq!(row(manual)["trigger_origin"], "manual");
    assert!(row(from_code)["trigger"].is_null());

    dal.schedule().delete(cron.id).await.expect("delete cron");
    dal.schedule()
        .delete(trigger.id)
        .await
        .expect("delete trigger");
}

/// CLOACINA-T-1640: after a delete of a schedule that fired, the execution
/// still names the schedule, in the detail and in the list. This is so for a
/// trigger that a new version of a package does not declare.
#[tokio::test]
#[serial]
async fn an_execution_names_its_schedule_after_the_delete_of_the_schedule() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let workflow = format!("t1568_{}", uuid::Uuid::new_v4().simple());

    let cron = schedule_of(
        &dal,
        NewSchedule::cron(&workflow, "0 2 * * *", UniversalTimestamp::now()),
    )
    .await;
    let execution = execution_of(&dal, &workflow).await;
    fire(&dal, &cron, execution).await;
    let before = detail_of(&state, &token, execution).await;
    assert_eq!(before["trigger"]["id"], cron.id.0.to_string());

    dal.schedule().delete(cron.id).await.expect("delete");

    let body = detail_of(&state, &token, execution).await;
    assert_eq!(body["trigger"], before["trigger"], "body: {body:?}");
    assert!(body["trigger_origin"].is_null(), "body: {body:?}");
    assert_eq!(body["status"], "Completed", "body: {body:?}");
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/tenants/public/executions?workflow={workflow}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (_, list) = send_request(build_router(state.clone()), request).await;
    assert_eq!(list["items"][0]["trigger"], before["trigger"], "{list:?}");
}
