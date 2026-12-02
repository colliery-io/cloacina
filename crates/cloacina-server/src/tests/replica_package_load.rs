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

//! A run asked for on a replica that has not loaded the package yet
//! (CLOACINA-T-1312). Two server states over one database stand for two
//! replicas behind a load balancer; each has its own tenant runners and its
//! own runtime. Needs Postgres, like the other router tests of this crate.

use super::*;

use cloacina::dal::DAL;
use cloacina::registry::PackageLoadMode;

/// The package and workflow names of the Python fixture.
const PACKAGE: &str = "test-fixture-python";
const WORKFLOW: &str = "test_fixture_python";

/// A replica as the server runs it: tenant runners that load packages from
/// their metadata document. Their reconcile timer is one hour, so in the test
/// each runner loads only at its start.
async fn replica_state() -> AppState {
    let mut state = test_state().await;
    state.package_load_mode = PackageLoadMode::MetadataOnly;
    state.tenant_runners = Arc::new(crate::tenant_runner_cache::TenantRunnerCache::new(
        std::num::NonZeroUsize::new(8).expect("cap"),
        runner_config_for_tenant_cache(
            Some(std::time::Duration::from_secs(3600)),
            "default",
            false,
            None,
            None,
            Default::default(),
            PackageLoadMode::MetadataOnly,
        ),
    ));
    state
}

/// A database of the tenant's schema that no server state owns.
fn tenant_database(tenant: &str) -> cloacina::Database {
    cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(tenant))
        .expect("tenant database")
}

/// The metadata document of the fixture, with one task, as a compiler
/// stores it.
fn fixture_document() -> cloacina::registry::PackageDescription {
    let task = serde_json::json!({
        "index": 0,
        "id": "only",
        "namespaced_id_template": format!("{{tenant}}::{PACKAGE}::{WORKFLOW}::only"),
        "dependencies": [],
        "trigger_rules": { "type": "Always" },
        "retry_policy": serde_json::to_value(cloacina::retry::RetryPolicy::default()).unwrap(),
    });
    serde_json::from_value(serde_json::json!({
        "format_version": cloacina::registry::PACKAGE_DESCRIPTION_VERSION,
        "language": "python",
        "described_by": "test",
        "package_name": PACKAGE,
        "workflow_name": WORKFLOW,
        "tasks": [task],
    }))
    .expect("document")
}

/// Marks the package built and stores its document, as the tenant's
/// compiler does.
async fn build(tenant: &str, package_id: uuid::Uuid) {
    let database = tenant_database(tenant);
    let registry = DAL::new(database.clone())
        .workflow_registry(cloacina::dal::UnifiedRegistryStorage::new(database));
    registry.claim_next_build().await.expect("claim the build");
    registry
        .mark_build_success(package_id, Vec::new())
        .await
        .expect("mark built");
    assert!(
        registry
            .store_package_description(package_id, &fixture_document())
            .await
            .expect("store the document"),
        "the row is not built"
    );
}

/// Whether the workflow is loaded in the tenant's runtime on this replica.
fn loaded_here(state: &AppState, tenant: &str) -> bool {
    state
        .tenant_runners
        .shared_runtime()
        .scoped_to_tenant(tenant)
        .get_workflow(WORKFLOW)
        .is_some()
}

fn request(
    method: &str,
    uri: String,
    token: &str,
    body: Option<serde_json::Value>,
) -> axum::http::Request<Body> {
    let builder = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"));
    match body {
        Some(body) => builder
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

/// A package is published through replica A, built, and in service: the
/// versions route shows it active, and replica A has loaded it. Replica B
/// has a runner for the tenant whose last pass was before the build. A run
/// asked for on replica B starts, as it does on replica A.
#[tokio::test]
#[serial]
async fn a_run_asked_on_a_replica_that_has_not_loaded_the_package_starts() {
    let cleanup = Cleanup::new();
    let replica_a = replica_state().await;
    let replica_b = replica_state().await;
    let token = create_test_api_key(&replica_a).await;
    let tenant = cleanup.tenant(&format!("t1312_{}", uuid::Uuid::new_v4().simple()));
    cloacina::database::DatabaseAdmin::new(replica_a.database.clone())
        .create_tenant(cloacina::database::TenantConfig {
            schema_name: tenant.clone(),
            username: tenant.clone(),
            password: "testpass123".to_string(),
        })
        .await
        .expect("create tenant");

    // Replica B has a runner for the tenant, as its runner pass makes one.
    // Its first pass runs now, before the package exists.
    crate::tenant_runner_cache::ensure_runner(&replica_b, &tenant)
        .await
        .expect("runner on replica B");

    // The publish goes through replica A.
    let package = std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture");
    let (boundary, body) = multipart_file_body(&package);
    let upload = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{tenant}/workflows"))
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let (status, body) = send_request(build_router(replica_a.clone()), upload).await;
    assert_eq!(status, StatusCode::CREATED, "upload: {body}");
    let package_id =
        uuid::Uuid::parse_str(body["package_id"].as_str().expect("package id")).expect("uuid");

    // Let the first passes of both runners end before the build.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    build(&tenant, package_id).await;

    // Replica A loads it: here a new runner, whose first pass runs at once,
    // stands for A's next timer pass.
    replica_a
        .tenant_runners
        .evict(&tenant)
        .await
        .expect("stop A's runner");
    crate::tenant_runner_cache::ensure_runner(&replica_a, &tenant)
        .await
        .expect("runner on replica A");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !loaded_here(&replica_a, &tenant) {
        assert!(
            std::time::Instant::now() < deadline,
            "replica A did not load the package"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    // The API shows the version in service, on either replica.
    let (status, versions) = send_request(
        build_router(replica_b.clone()),
        request(
            "GET",
            format!("/v1/tenants/{tenant}/workflows/{PACKAGE}/versions"),
            &token,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "versions: {versions}");
    assert_eq!(versions["items"][0]["active"], true, "versions: {versions}");
    assert_eq!(
        versions["items"][0]["build_status"], "success",
        "versions: {versions}"
    );

    // Replica B has not loaded it: its timer has not come.
    assert!(
        !loaded_here(&replica_b, &tenant),
        "replica B loaded the package before the request; the test did not set up the gap"
    );

    let execute = |state: &AppState| {
        send_request(
            build_router(state.clone()),
            request(
                "POST",
                format!("/v1/tenants/{tenant}/workflows/{WORKFLOW}/execute"),
                &token,
                Some(serde_json::json!({ "context": {} })),
            ),
        )
    };
    let (on_a, on_a_body) = execute(&replica_a).await;
    let (on_b, on_b_body) = execute(&replica_b).await;

    let _ = replica_a.tenant_runners.shutdown_all().await;
    let _ = replica_b.tenant_runners.shutdown_all().await;
    replica_a.tenant_databases.evict(&tenant).await;
    replica_b.tenant_databases.evict(&tenant).await;

    assert_eq!(on_a, StatusCode::ACCEPTED, "replica A: {on_a_body}");
    assert_eq!(
        on_b,
        StatusCode::ACCEPTED,
        "replica B, which has not loaded the package: {on_b_body}"
    );
}
