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

//! Each schedule opens by its own id (CLOACINA-T-1570). Two cron schedules of
//! one workflow have no trigger name, so the workflow name names both; the id
//! names one. These tests need Postgres, like the other router tests.

use super::*;

use cloacina::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};
use cloacina::models::schedule::{NewSchedule, Schedule};

async fn call(
    state: &AppState,
    token: &str,
    method: &str,
    path: &str,
) -> (StatusCode, serde_json::Value) {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(format!("/v1/tenants/public/triggers/{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    send_request(build_router(state.clone()), request).await
}

/// A schedule that no scheduler of the test server fires: `enabled` is false.
async fn schedule_of(dal: &cloacina::dal::DAL, mut new: NewSchedule) -> Schedule {
    new.enabled = Some(UniversalBool::new(false));
    dal.schedule().create(new).await.expect("schedule")
}

async fn paused(dal: &cloacina::dal::DAL, id: UniversalUuid) -> bool {
    dal.schedule()
        .get_by_id(id)
        .await
        .expect("schedule")
        .paused
        .is_true()
}

/// A workflow has the cron schedule of its package and a named instance with a
/// cron schedule. Each opens, pauses and resumes by its own id; the workflow
/// name still opens one of them.
#[tokio::test]
#[serial]
async fn two_cron_schedules_of_one_workflow_each_open_by_id() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let workflow = format!("t1570_{}", uuid::Uuid::new_v4().simple());

    let package_cron = schedule_of(
        &dal,
        NewSchedule::cron(&workflow, "0 2 * * *", UniversalTimestamp::now()),
    )
    .await;
    let mut instance = NewSchedule::cron(&workflow, "30 4 * * *", UniversalTimestamp::now());
    instance.instance_name = Some("nightly-eu".into());
    let instance_cron = schedule_of(&dal, instance).await;

    for (schedule, cron) in [(&package_cron, "0 2 * * *"), (&instance_cron, "30 4 * * *")] {
        let id = schedule.id.0.to_string();
        let (status, body) = call(&state, &token, "GET", &id).await;
        assert_eq!(status, StatusCode::OK, "body: {body:?}");
        assert_eq!(body["schedule"]["id"], id, "body: {body:?}");
        assert_eq!(body["schedule"]["cron_expression"], cron, "body: {body:?}");
    }

    // The name route still answers, with one of the two.
    let (status, body) = call(&state, &token, "GET", &workflow).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let id = body["schedule"]["id"].as_str().expect("id").to_string();
    assert!(
        id == package_cron.id.0.to_string() || id == instance_cron.id.0.to_string(),
        "body: {body:?}"
    );

    // Pause and resume by id change that schedule only.
    let instance_id = instance_cron.id.0.to_string();
    let (status, body) = call(&state, &token, "POST", &format!("{instance_id}/pause")).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert_eq!(body["id"], instance_id, "body: {body:?}");
    assert!(paused(&dal, instance_cron.id).await);
    assert!(!paused(&dal, package_cron.id).await);
    let (status, body) = call(&state, &token, "POST", &format!("{instance_id}/resume")).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert!(!paused(&dal, instance_cron.id).await);

    // An id that names no schedule is not found.
    let (status, body) = call(&state, &token, "GET", &uuid::Uuid::new_v4().to_string()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body:?}");
    assert_eq!(body["code"], "trigger_not_found", "body: {body:?}");

    dal.schedule()
        .delete(package_cron.id)
        .await
        .expect("delete");
    dal.schedule()
        .delete(instance_cron.id)
        .await
        .expect("delete");
}
