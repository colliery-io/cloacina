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

//! The source of a package (CLOACINA-T-1372). The `[metadata] source` of the
//! uploaded `package.toml` shows in the versions list, in the package detail
//! and in each execution. The tenant setting `refuse_dirty_packages` refuses a
//! dirty package at upload. These tests need Postgres, like the other router
//! tests of this crate.
//!
//! Each test makes its own tenant (a schema) and removes it.

use super::*;

use cloacina::database::universal_types::{UniversalTimestamp, UniversalUuid};
use cloacina::models::workflow_execution::NewWorkflowExecution;

const COMMIT: &str = "4f6c0a9e1b2d3c4e5f60718293a4b5c6d7e8f901";
const REPOSITORY: &str = "https://git.example.com/team/jobs.git";

/// A fixture package with `source` added under `[metadata]`.
fn package_with_source(fixture: &str, dirty: bool) -> Vec<u8> {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("in.cloacina");
    std::fs::write(&archive, std::fs::read(fixture_path(fixture)).unwrap()).unwrap();
    let extract = tmp.path().join("x");
    std::fs::create_dir_all(&extract).unwrap();
    let dir = cloacina::cloacina_workflow_plugin::unpack_limit::unpack_package(&archive, &extract)
        .expect("unpack");
    let manifest = dir.join("package.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let text = text.replacen(
        "[metadata]\n",
        &format!(
            "[metadata]\nsource = {{ repository = \"{REPOSITORY}\", commit = \"{COMMIT}\", \
             path = \"packages/jobs\", dirty = {dirty} }}\n"
        ),
        1,
    );
    std::fs::write(&manifest, text).unwrap();
    let out = tmp.path().join("out.cloacina");
    let produced =
        cloacina::cloacina_workflow_plugin::fidius_core::package::pack_package(&dir, Some(&out))
            .expect("pack");
    std::fs::read(produced.path).unwrap()
}

async fn make_tenant(cleanup: &Cleanup, state: &AppState, label: &str) -> String {
    let name = cleanup.tenant(&format!(
        "t1372_{}_{}",
        label,
        uuid::Uuid::new_v4().simple()
    ));
    cloacina::database::DatabaseAdmin::new(state.database.clone())
        .create_tenant(cloacina::database::TenantConfig {
            schema_name: name.clone(),
            username: name.clone(),
            password: "testpass123".to_string(),
        })
        .await
        .expect("create tenant");
    name
}

fn tenant_database(tenant: &str) -> cloacina::Database {
    cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(tenant))
        .expect("tenant database")
}

async fn clean_up(state: &AppState, tenant: &str) {
    let _ = state.tenant_runners.shutdown_all().await;
    state.tenant_databases.evict(tenant).await;
    let _ = cloacina::database::DatabaseAdmin::new(state.database.clone())
        .remove_tenant(tenant, tenant)
        .await;
}

async fn upload(
    state: &AppState,
    tenant: &str,
    token: &str,
    bytes: &[u8],
) -> (StatusCode, serde_json::Value) {
    let (boundary, body) = multipart_upload_body(bytes, None);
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
    send_request(build_router(state.clone()), req).await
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

fn assert_source(source: &serde_json::Value, dirty: bool) {
    assert_eq!(source["repository"], REPOSITORY, "{source}");
    assert_eq!(source["commit"], COMMIT, "{source}");
    assert_eq!(source["path"], "packages/jobs", "{source}");
    assert_eq!(source["dirty"], dirty, "{source}");
}

/// A Python package with a source. The versions list, the package detail (by
/// name and by id) and an execution pinned to the version show the source.
#[tokio::test]
#[serial]
async fn the_source_of_a_python_package_shows_in_versions_detail_and_execution() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_tenant(&cleanup, &state, "routes").await;

    let answer = upload(
        &state,
        &tenant,
        &token,
        &package_with_source("python-workflow.cloacina", true),
    )
    .await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    let package_id = answer.1["package_id"].as_str().unwrap().to_string();

    let (status, body) = get(
        &state,
        &token,
        &format!("/v1/tenants/{tenant}/workflows/test-fixture-python/versions"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert_source(&body["items"][0]["source"], true);

    // The candidate row by id; the build has not run.
    let (status, body) = get(
        &state,
        &token,
        &format!("/v1/tenants/{tenant}/workflows/{package_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert_source(&body["source"], true);

    // An execution pinned to the version: the pin names it, the route adds
    // its source.
    let dal = cloacina::dal::DAL::new(tenant_database(&tenant));
    let run = dal
        .workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: "test_fixture_python".into(),
            workflow_version: "1.0".into(),
            status: "Completed".into(),
            context_id: None,
        })
        .await
        .expect("workflow execution")
        .id;
    let pin = cloacina::dal::unified::models::WorkflowExecutionPackagePin {
        workflow_execution_id: run,
        package_name: "test-fixture-python".into(),
        package_id: UniversalUuid(uuid::Uuid::parse_str(&package_id).unwrap()),
        version: "1.0.0".into(),
        created_at: UniversalTimestamp::now(),
    };
    {
        use cloacina::database::schema::unified::workflow_execution_package_pins;
        use diesel::prelude::*;
        let conn = tenant_database(&tenant)
            .get_postgres_connection()
            .await
            .expect("connection");
        conn.interact(move |conn| {
            diesel::insert_into(workflow_execution_package_pins::table)
                .values(&pin)
                .execute(conn)
        })
        .await
        .expect("interact")
        .expect("insert pin");
    }
    let (status, body) = get(
        &state,
        &token,
        &format!("/v1/tenants/{tenant}/executions/{}", run.0),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let packages = body["packages"].as_array().expect("packages");
    assert_eq!(packages.len(), 1, "{body:?}");
    assert_eq!(packages[0]["package_name"], "test-fixture-python");
    assert_eq!(packages[0]["version"], "1.0.0");
    assert_eq!(packages[0]["package_id"], package_id.as_str());
    assert_source(&packages[0]["source"], true);

    clean_up(&state, &tenant).await;
}

/// A package with no source: the versions list has no `source`, and an
/// execution with no pin has no packages.
#[tokio::test]
#[serial]
async fn a_package_with_no_source_shows_none() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_tenant(&cleanup, &state, "none").await;

    let bytes = std::fs::read(fixture_path("rust-workflow.cloacina")).unwrap();
    let answer = upload(&state, &tenant, &token, &bytes).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    let (status, body) = get(
        &state,
        &token,
        &format!("/v1/tenants/{tenant}/workflows/test-fixture-rust/versions"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert!(body["items"][0].get("source").is_none(), "{body:?}");

    let dal = cloacina::dal::DAL::new(tenant_database(&tenant));
    let run = dal
        .workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: "unpinned".into(),
            workflow_version: "1.0".into(),
            status: "Completed".into(),
            context_id: None,
        })
        .await
        .expect("workflow execution")
        .id;
    let (status, body) = get(
        &state,
        &token,
        &format!("/v1/tenants/{tenant}/executions/{}", run.0),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert_eq!(body["packages"], serde_json::json!([]));

    clean_up(&state, &tenant).await;
}

/// A key of `tenant` with `role`, not a platform admin.
async fn tenant_token(state: &AppState, tenant: &str, role: &str) -> String {
    let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
    cloacina::dal::DAL::new(state.database.clone())
        .api_keys()
        .create_key(&hash, &format!("t1372-{role}"), Some(tenant), false, role)
        .await
        .expect("tenant key");
    plaintext
}

async fn patch_settings(
    state: &AppState,
    tenant: &str,
    token: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let req = axum::http::Request::builder()
        .method("PATCH")
        .uri(format!("/v1/tenants/{tenant}/settings"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    send_request(build_router(state.clone()), req).await
}

/// The setting `refuse_dirty_packages` of a tenant. It is false by default.
/// The admin of the tenant sets it and reads it through the route. The setting
/// of one tenant does not change another tenant.
#[tokio::test]
#[serial]
async fn the_dirty_setting_defaults_false_and_is_per_tenant() {
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let a = make_tenant(&cleanup, &state, "seta").await;
    let b = make_tenant(&cleanup, &state, "setb").await;
    let admin_a = tenant_token(&state, &a, "admin").await;
    let admin_b = tenant_token(&state, &b, "admin").await;

    for (tenant, token) in [(&a, &admin_a), (&b, &admin_b)] {
        let (status, body) = get(&state, token, &format!("/v1/tenants/{tenant}/settings")).await;
        assert_eq!(status, StatusCode::OK, "body: {body:?}");
        assert_eq!(
            body,
            serde_json::json!({ "tenant_id": tenant, "refuse_dirty_packages": false })
        );
    }

    let (status, body) = patch_settings(
        &state,
        &a,
        &admin_a,
        serde_json::json!({ "refuse_dirty_packages": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert_eq!(body["refuse_dirty_packages"], true);
    let (_, body) = get(&state, &admin_a, &format!("/v1/tenants/{a}/settings")).await;
    assert_eq!(body["refuse_dirty_packages"], true, "{body:?}");
    let (_, body) = get(&state, &admin_b, &format!("/v1/tenants/{b}/settings")).await;
    assert_eq!(body["refuse_dirty_packages"], false, "{body:?}");

    // An empty body changes nothing; an unknown field is refused.
    let (status, body) = patch_settings(&state, &a, &admin_a, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert_eq!(body["refuse_dirty_packages"], true);
    let (status, body) =
        patch_settings(&state, &a, &admin_a, serde_json::json!({ "nope": true })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body:?}");
    assert_eq!(body["code"], "invalid_request", "{body:?}");

    // Back to false.
    let (_, body) = patch_settings(
        &state,
        &a,
        &admin_a,
        serde_json::json!({ "refuse_dirty_packages": false }),
    )
    .await;
    assert_eq!(body["refuse_dirty_packages"], false, "{body:?}");

    // The change is in the tenant's audit record.
    let (status, body) = get(&state, &admin_a, &format!("/v1/tenants/{a}/audit")).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let actions: Vec<&str> = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(actions.contains(&"settings.set"), "{actions:?}");

    clean_up(&state, &a).await;
    clean_up(&state, &b).await;
}

/// Only a tenant admin of the tenant, or a platform admin, reads or sets the
/// setting. The server refuses a `write` or `read` key of the tenant, and the
/// admin of another tenant.
#[tokio::test]
#[serial]
async fn a_key_that_is_not_the_tenant_admin_cannot_set_the_dirty_setting() {
    let state = test_state().await;
    let platform = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = make_tenant(&cleanup, &state, "authza").await;
    let b = make_tenant(&cleanup, &state, "authzb").await;
    let set = serde_json::json!({ "refuse_dirty_packages": true });

    for token in [
        tenant_token(&state, &a, "write").await,
        tenant_token(&state, &a, "read").await,
        tenant_token(&state, &b, "admin").await,
    ] {
        let (status, body) = patch_settings(&state, &a, &token, set.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body: {body:?}");
        let (status, body) = get(&state, &token, &format!("/v1/tenants/{a}/settings")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body: {body:?}");
    }
    let (_, body) = get(&state, &platform, &format!("/v1/tenants/{a}/settings")).await;
    assert_eq!(body["refuse_dirty_packages"], false, "{body:?}");

    // A platform admin sets it for any tenant.
    let (status, body) = patch_settings(&state, &a, &platform, set).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    assert_eq!(body["refuse_dirty_packages"], true);

    clean_up(&state, &a).await;
    clean_up(&state, &b).await;
}

/// With the setting on, the server refuses a dirty package with
/// `400 dirty_package` and stores nothing. It accepts a clean package and a
/// package with no source. Another tenant with the setting off accepts the
/// dirty package.
#[tokio::test]
#[serial]
async fn a_dirty_package_is_refused_only_in_the_tenant_that_refuses_them() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_tenant(&cleanup, &state, "dirty").await;
    let other = make_tenant(&cleanup, &state, "dirtyok").await;
    let admin = tenant_token(&state, &tenant, "admin").await;
    let (status, body) = patch_settings(
        &state,
        &tenant,
        &admin,
        serde_json::json!({ "refuse_dirty_packages": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");

    for fixture in ["rust-workflow.cloacina", "python-workflow.cloacina"] {
        let answer = upload(&state, &tenant, &token, &package_with_source(fixture, true)).await;
        assert_eq!(answer.0, StatusCode::BAD_REQUEST, "body: {:?}", answer.1);
        assert_eq!(answer.1["code"], "dirty_package", "body: {:?}", answer.1);
        let message = answer.1["error"].as_str().unwrap_or_default().to_string();
        assert!(message.contains("not committed"), "{message}");
        assert!(message.contains("refuse_dirty_packages"), "{message}");
    }
    let (status, _) = get(
        &state,
        &token,
        &format!("/v1/tenants/{tenant}/workflows/test-fixture-rust/versions"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a refused package is not stored"
    );

    let clean = upload(
        &state,
        &tenant,
        &token,
        &package_with_source("rust-workflow.cloacina", false),
    )
    .await;
    assert_eq!(clean.0, StatusCode::CREATED, "body: {:?}", clean.1);
    let bare = std::fs::read(fixture_path("python-workflow.cloacina")).unwrap();
    let answer = upload(&state, &tenant, &token, &bare).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);

    // The other tenant has the default (off): the dirty package is accepted.
    let answer = upload(
        &state,
        &other,
        &token,
        &package_with_source("rust-workflow.cloacina", true),
    )
    .await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);

    clean_up(&state, &tenant).await;
    clean_up(&state, &other).await;
}
