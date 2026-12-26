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

//! `GET /v1/compiler/status` counts the packages of each tenant
//! (CLOACINA-T-1612), on Postgres. Before, it read the admin database only,
//! so it said `pending: 0` while a package of a tenant waited.

use super::*;

use cloacina::dal::UnifiedRegistryStorage;
use cloacina::database::{DatabaseAdmin, TenantConfig};
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;

#[tokio::test]
#[serial]
async fn the_compiler_status_counts_a_pending_package_of_a_tenant() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let admin = DatabaseAdmin::new(state.database.clone());
    let tenant = cleanup.tenant(&format!(
        "t1612_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    admin
        .create_tenant(TenantConfig {
            schema_name: tenant.clone(),
            username: tenant.clone(),
            password: String::new(),
        })
        .await
        .expect("create tenant");

    // An upload to the tenant: the package waits for a compiler.
    let tenant_db =
        cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(&tenant))
            .expect("tenant database");
    let mut registry = WorkflowRegistryImpl::new(
        UnifiedRegistryStorage::new(tenant_db.clone()),
        tenant_db.clone(),
    )
    .expect("registry");
    let package = std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture");
    registry
        .register_workflow_package(package)
        .await
        .expect("upload");

    let request = axum::http::Request::builder()
        .method("GET")
        .uri("/v1/compiler/status")
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), request).await;

    tenant_db.close();
    let _ = admin.remove_tenant(&tenant, &tenant).await;

    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let mine: Vec<&serde_json::Value> = body["tenants"]
        .as_array()
        .expect("tenants")
        .iter()
        .filter(|queue| queue["tenant"] == tenant.as_str())
        .collect();
    assert_eq!(
        mine,
        vec![&serde_json::json!({"tenant": tenant, "pending": 1, "building": 0})],
        "body: {body:?}"
    );
    assert!(
        body["pending"].as_u64().expect("pending") >= 1,
        "body: {body:?}"
    );
    assert_ne!(body["status"], "idle", "body: {body:?}");
}
