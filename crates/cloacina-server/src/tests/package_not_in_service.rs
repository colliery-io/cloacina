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

//! A package with no version in service (CLOACINA-T-1636): its first version
//! waits for its build. The workflow list has it only on request, with its
//! build state, and the detail and the source open by its name. These tests
//! need Postgres, like the other router tests of this crate.
//!
//! The test makes its own tenant (a schema) and removes it.

use cloacina::dal::UnifiedRegistryStorage;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;

use super::support::{make_state_tenant, sql};
use super::*;

const PACKAGE: &str = "test-fixture-python";

async fn clean_up(state: &AppState, tenant: &str) {
    let _ = state.tenant_runners.shutdown_all().await;
    state.tenant_databases.evict(tenant).await;
    let _ = cloacina::database::DatabaseAdmin::new(state.database.clone())
        .remove_tenant(tenant, tenant)
        .await;
}

async fn get(state: &AppState, token: &str, uri: &str) -> (StatusCode, serde_json::Value) {
    let req = axum::http::Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    send_request(build_router(state.clone()), req).await
}

#[tokio::test]
#[serial]
async fn a_first_version_that_waits_is_listed_on_request_and_opens_by_name() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1636", "routes").await;

    let (boundary, body) = multipart_upload_body(
        &std::fs::read(fixture_path("python-workflow.cloacina")).unwrap(),
        None,
    );
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{tenant}/workflows"))
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let (status, uploaded) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::CREATED, "body: {uploaded:?}");
    let package_id = uploaded["package_id"].as_str().unwrap().to_string();

    // No compiler runs in this test: the package stays `pending`.
    let base = format!("/v1/tenants/{tenant}/workflows");
    let plain = get(&state, &token, &base).await;
    let with_unbuilt = get(&state, &token, &format!("{base}?include_unbuilt=true")).await;
    let by_name = get(&state, &token, &format!("{base}/{PACKAGE}")).await;
    let source = get(&state, &token, &format!("{base}/{PACKAGE}/source")).await;
    let unknown = get(&state, &token, &format!("{base}/no-such-package")).await;
    clean_up(&state, &tenant).await;

    // The plain list has only the packages in service.
    assert_eq!(plain.0, StatusCode::OK, "body: {:?}", plain.1);
    assert_eq!(plain.1["items"], serde_json::json!([]), "{:?}", plain.1);

    assert_eq!(with_unbuilt.0, StatusCode::OK, "body: {:?}", with_unbuilt.1);
    let items = with_unbuilt.1["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["id"], package_id.as_str());
    assert_eq!(items[0]["package_name"], PACKAGE);
    assert_eq!(items[0]["build_status"], "pending");

    assert_eq!(by_name.0, StatusCode::OK, "body: {:?}", by_name.1);
    assert_eq!(by_name.1["id"], package_id.as_str());
    assert_eq!(by_name.1["build_status"], "pending");

    assert_eq!(source.0, StatusCode::OK, "body: {:?}", source.1);
    assert_eq!(source.1["id"], package_id.as_str());

    assert_eq!(unknown.0, StatusCode::NOT_FOUND, "body: {:?}", unknown.1);
    assert_eq!(unknown.1["code"], "workflow_not_found");
}

/// CLOACINA-T-1660: the list has the packages in the order of their names. A
/// write to one row (here a pause) does not move it. The test makes the
/// statistics of the table: with them, Postgres reads the table and not the
/// index on the name.
#[tokio::test]
#[serial]
async fn the_list_keeps_its_order_when_a_row_changes() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1660", "routes").await;
    let db = state
        .tenant_databases
        .resolve(&tenant, &state.database)
        .await
        .unwrap();
    let mut registry =
        WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db).unwrap();
    for archive in ["python-workflow.cloacina", "rust-workflow.cloacina"] {
        let id = registry
            .register_workflow_package(std::fs::read(fixture_path(archive)).unwrap())
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();
        registry.mark_build_success(id, Vec::new()).await.unwrap();
    }

    let base = format!("/v1/tenants/{tenant}/workflows");
    let mut seen = Vec::new();
    for paused in [None, Some("test-fixture-python"), Some("test-fixture-rust")] {
        if let Some(package) = paused {
            assert!(
                registry
                    .set_workflow_paused(package, true)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        sql(&state, format!("ANALYZE \"{tenant}\".workflow_packages")).await;
        let list = get(&state, &token, &base).await;
        let names: Vec<String> = list.1["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|w| w["package_name"].as_str().unwrap().to_string())
            .collect();
        seen.push(names);
    }
    clean_up(&state, &tenant).await;

    let by_name = ["test-fixture-python", "test-fixture-rust"];
    assert_eq!(seen, [by_name, by_name, by_name]);
}

/// CLOACINA-T-1665: a version that built and did not load. The list, the
/// detail, the versions and the answer to a run request say so, with the
/// reason.
#[tokio::test]
#[serial]
async fn a_version_whose_load_failed_shows_its_state_and_reason() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1665", "routes").await;
    let db = state
        .tenant_databases
        .resolve(&tenant, &state.database)
        .await
        .unwrap();
    let mut registry =
        WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db).unwrap();
    // No runner of the tenant runs, so only this test writes the load state.
    let id = registry
        .register_workflow_package(std::fs::read(fixture_path("python-workflow.cloacina")).unwrap())
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();
    registry.mark_build_success(id, Vec::new()).await.unwrap();

    let base = format!("/v1/tenants/{tenant}/workflows");
    let mut seen = Vec::new();
    for error in [None, Some("the condition does not parse")] {
        if error.is_some() {
            registry.record_package_load(id, error).await.unwrap();
        }
        let list = get(&state, &token, &base).await;
        let detail = get(&state, &token, &format!("{base}/{PACKAGE}")).await;
        let versions = get(&state, &token, &format!("{base}/{PACKAGE}/versions")).await;
        seen.push([
            list.1["items"][0].clone(),
            detail.1,
            versions.1["items"][0].clone(),
        ]);
    }
    let answer = crate::routes::executions::not_loaded_or_not_found(&state, &tenant, PACKAGE).await;
    let answer = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .unwrap();
    registry.record_package_load(id, None).await.unwrap();
    let loaded = get(&state, &token, &base).await;
    clean_up(&state, &tenant).await;

    for body in &seen[0] {
        assert_eq!(body["build_status"], "success", "{body}");
        assert_eq!(body["load_status"], "waiting", "{body}");
        assert_eq!(body["load_error"], serde_json::Value::Null, "{body}");
    }
    for body in &seen[1] {
        assert_eq!(body["load_status"], "failed", "{body}");
        assert_eq!(body["load_error"], "the condition does not parse", "{body}");
    }
    assert!(
        seen[1][1]["not_loaded_reason"].is_string(),
        "{}",
        seen[1][1]
    );
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(answer["code"], "workflow_not_loaded");
    assert!(
        answer["error"]
            .as_str()
            .unwrap()
            .ends_with("its load failed: the condition does not parse"),
        "{answer}"
    );
    assert_eq!(loaded.1["items"][0]["load_status"], "loaded");
}
