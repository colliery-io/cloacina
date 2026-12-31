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

//! The build limits of a package at upload (CLOACINA-T-1485). The server
//! refuses an upload whose `[metadata.build]` is over a cap, and the error
//! names the cap. An upload within the caps keeps its section on the build
//! row, and the claim of the row gives it back. They need Postgres, like the other
//! router tests of this crate.

use super::*;

use cloacina::cloacina_workflow_plugin::{BuildLimits, BuildPolicy, BuildValues};

/// A fixture package with `build` (TOML lines) as its `[metadata.build]`.
/// `None`: the fixture as it is.
fn package_with_build(fixture: &str, build: Option<&str>) -> Vec<u8> {
    let bytes = std::fs::read(fixture_path(fixture)).unwrap();
    let Some(build) = build else {
        return bytes;
    };
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("in.cloacina");
    std::fs::write(&archive, bytes).unwrap();
    let extract = tmp.path().join("x");
    std::fs::create_dir_all(&extract).unwrap();
    let dir = cloacina::cloacina_workflow_plugin::unpack_limit::unpack_package(&archive, &extract)
        .expect("unpack");
    let manifest = dir.join("package.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, format!("{text}\n[metadata.build]\n{build}")).unwrap();
    let out = tmp.path().join("out.cloacina");
    let produced =
        cloacina::cloacina_workflow_plugin::fidius_core::package::pack_package(&dir, Some(&out))
            .expect("pack");
    std::fs::read(produced.path).unwrap()
}

pub(super) fn policy() -> BuildPolicy {
    let values = |cpu: &str, memory_request: &str, memory_limit: &str, timeout_s| BuildValues {
        cpu_request: cpu.to_string(),
        cpu_limit: cpu.to_string(),
        memory_request: memory_request.to_string(),
        memory_limit: memory_limit.to_string(),
        timeout_s,
    };
    BuildPolicy::new(
        values("1", "4Gi", "6Gi", 600),
        values("8", "16Gi", "16Gi", 3600),
    )
    .unwrap()
}

pub(super) async fn make_tenant(cleanup: &Cleanup, state: &AppState) -> String {
    let name = cleanup.tenant(&format!("t1485_{}", uuid::Uuid::new_v4().simple()));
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

pub(super) async fn clean_up(state: &AppState, tenant: &str) {
    let _ = state.tenant_runners.shutdown_all().await;
    state.tenant_databases.evict(tenant).await;
    let _ = cloacina::database::DatabaseAdmin::new(state.database.clone())
        .remove_tenant(tenant, tenant)
        .await;
}

pub(super) async fn upload(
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

/// The `[metadata.build]` of the next row a build claims.
async fn claimed_limits(tenant: &str) -> Option<String> {
    let db = cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(tenant))
        .expect("tenant database");
    cloacina::registry::workflow_registry::claim_next_build(&db)
        .await
        .expect("claim")
        .expect("a pending row")
        .build_limits
}

/// Over a cap: refused, and the error names the value and the cap. Within
/// the caps: stored with the row, and the claim gives it back.
#[tokio::test]
#[serial]
async fn an_upload_over_a_cap_is_refused_and_one_within_keeps_its_limits() {
    let mut state = test_state().await;
    state.build_policy = Some(policy());
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_tenant(&cleanup, &state).await;

    let over = package_with_build(
        "python-workflow.cloacina",
        Some("cpu_limit = \"4\"\nmemory_limit = \"32Gi\"\n"),
    );
    let (status, body) = upload(&state, &tenant, &token, &over).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body:?}");
    assert_eq!(body["code"], "build_limits_refused", "{body:?}");
    let message = body["error"].as_str().unwrap_or_default();
    assert!(message.contains("memory_limit = '32Gi'"), "{message}");
    assert!(message.contains("cap of '16Gi'"), "{message}");

    let within = package_with_build(
        "python-workflow.cloacina",
        Some("cpu_request = \"4\"\ncpu_limit = \"4\"\nmemory_limit = \"12Gi\"\ntimeout_s = 1800\n"),
    );
    let (status, body) = upload(&state, &tenant, &token, &within).await;
    assert_eq!(status, StatusCode::CREATED, "body: {body:?}");
    let stored: BuildLimits =
        serde_json::from_str(&claimed_limits(&tenant).await.expect("stored limits")).unwrap();
    assert_eq!(
        stored,
        BuildLimits {
            cpu_request: Some("4".to_string()),
            cpu_limit: Some("4".to_string()),
            memory_limit: Some("12Gi".to_string()),
            timeout_s: Some(1800),
            ..BuildLimits::default()
        }
    );

    clean_up(&state, &tenant).await;
}

/// The row of a package with no build section holds none: its build takes
/// the defaults, as before this change.
#[tokio::test]
#[serial]
async fn a_package_with_no_build_section_stores_none() {
    let mut state = test_state().await;
    state.build_policy = Some(policy());
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_tenant(&cleanup, &state).await;

    let plain = package_with_build("python-workflow.cloacina", None);
    let (status, body) = upload(&state, &tenant, &token, &plain).await;
    assert_eq!(status, StatusCode::CREATED, "body: {body:?}");
    assert_eq!(claimed_limits(&tenant).await, None);

    clean_up(&state, &tenant).await;
}

/// The upload refuses a section that does not read, caps or not.
#[tokio::test]
#[serial]
async fn a_build_section_that_does_not_read_is_refused() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_tenant(&cleanup, &state).await;

    let bad = package_with_build(
        "python-workflow.cloacina",
        Some("memory_limit = \"12GB\"\n"),
    );
    let (status, body) = upload(&state, &tenant, &token, &bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body:?}");
    let message = body["error"].as_str().unwrap_or_default();
    assert!(message.contains("memory_limit"), "{message}");

    clean_up(&state, &tenant).await;
}
