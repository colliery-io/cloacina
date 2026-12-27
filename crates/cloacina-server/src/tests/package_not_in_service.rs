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

use super::support::make_state_tenant;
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
