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

//! CLOACINA-T-1561: the checks of the execute route before a run starts.
//! These tests need Postgres, like the other router tests.

use super::role_cleanup::Cleanup;
use super::secret_binding_routes::{
    admin_key, package_declaring_warehouse, post, remove_rows_of, runs_of,
};
use super::support::make_state_tenant;
use super::*;

/// A paused workflow gets 409 `workflow_paused`, and no run starts.
#[tokio::test]
#[serial]
async fn a_paused_workflow_is_refused_and_no_run_starts() {
    let state = test_state().await;
    let token = admin_key(&state).await;
    let name = package_declaring_warehouse(&state, &token).await;

    let (status, body) = send_request(
        build_router(state.clone()),
        post(
            format!("/v1/tenants/public/workflows/{name}/pause"),
            &token,
            serde_json::json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "pause: {body}");

    let (status, body) = send_request(
        build_router(state.clone()),
        post(
            format!("/v1/tenants/public/workflows/{name}/execute"),
            &token,
            serde_json::json!({}),
        ),
    )
    .await;
    let runs = runs_of(&state, &name).await;
    remove_rows_of(&state, &name).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "workflow_paused", "{body}");
    assert_eq!(runs, 0, "a run started");
}

/// A tenant that did not install the workflow gets 404
/// `workflow_not_found` (CLOACINA-T-0901).
#[tokio::test]
#[serial]
async fn a_workflow_that_the_tenant_did_not_install_is_not_found() {
    let state = test_state().await;
    let token = admin_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1561", "gate").await;

    let (status, body) = send_request(
        build_router(state.clone()),
        post(
            format!("/v1/tenants/{tenant}/workflows/no_such_workflow_1561/execute"),
            &token,
            serde_json::json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "workflow_not_found", "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("is not registered for tenant")),
        "{body}"
    );
}
