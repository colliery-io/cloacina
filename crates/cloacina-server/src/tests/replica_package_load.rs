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

//! A request on a replica that has not loaded the package yet
//! (CLOACINA-T-1312). Two server states over one database stand for two
//! replicas behind a load balancer; each has its own tenant runners, runtime
//! and graph scheduler. Needs Postgres, like the other router tests of this
//! crate.

use super::*;

use cloacina::dal::DAL;
use cloacina::registry::{PackageDescription, PackageLoadMode};

/// The package and workflow names of the Python fixture.
const PACKAGE: &str = "test-fixture-python";
const WORKFLOW: &str = "test_fixture_python";
/// The graph of [`graph_document`].
const GRAPH: &str = "t1312_graph";

/// A replica as the server runs it: tenant runners that load packages from
/// their metadata document into this state's runtime and graph scheduler.
/// Their reconcile timer is one hour, so in these tests a runner loads at its
/// start and when a request asks it to.
async fn replica_state() -> AppState {
    let mut state = test_state().await;
    state.package_load_mode = PackageLoadMode::MetadataOnly;
    state.tenant_runners = Arc::new(
        crate::tenant_runner_cache::TenantRunnerCache::new(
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
        )
        .with_graph_scheduler(state.graph_scheduler.clone()),
    );
    state
}

/// A database of the tenant's schema that no server state owns.
fn tenant_database(tenant: &str) -> cloacina::Database {
    cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(tenant))
        .expect("tenant database")
}

/// The metadata document of the fixture's workflow, with one task, as a
/// compiler stores it.
fn workflow_document() -> PackageDescription {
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

/// A document with a reactor and a computation graph and no workflow.
fn graph_document() -> PackageDescription {
    let accumulators = serde_json::json!([{
        "name": "t1312_alpha",
        "accumulator_type": "passthrough",
        "config": {},
    }]);
    serde_json::from_value(serde_json::json!({
        "format_version": cloacina::registry::PACKAGE_DESCRIPTION_VERSION,
        "language": "python",
        "described_by": "test",
        "package_name": PACKAGE,
        "workflow_name": "",
        "tasks": [],
        "reactors": [{
            "name": "t1312_rx",
            "package_name": PACKAGE,
            "reaction_mode": "when_any",
            "accumulators": accumulators,
            "criteria_accumulators": [],
            "member": null,
        }],
        "graph": {
            "graph_name": GRAPH,
            "package_name": PACKAGE,
            "reaction_mode": "when_any",
            "input_strategy": "latest",
            "accumulators": accumulators,
            "trigger_reactor": "t1312_rx",
            "graph_data_json": null,
        },
    }))
    .expect("graph document")
}

/// Marks the package built, as the tenant's compiler does, and stores
/// `document` when there is one.
async fn build(tenant: &str, package_id: uuid::Uuid, document: Option<PackageDescription>) {
    let database = tenant_database(tenant);
    let registry = DAL::new(database.clone())
        .workflow_registry(cloacina::dal::UnifiedRegistryStorage::new(database));
    registry.claim_next_build().await.expect("claim the build");
    registry
        .mark_build_success(package_id, Vec::new())
        .await
        .expect("mark built");
    if let Some(document) = document {
        assert!(
            registry
                .store_package_description(package_id, &document)
                .await
                .expect("store the document"),
            "the row is not built"
        );
    }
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

/// Two replicas and a tenant whose package was published through replica A
/// and then built. Replica B got its runner before the build, as its runner
/// pass makes one, so it has not loaded the package.
struct Published {
    replica_a: AppState,
    replica_b: AppState,
    /// An admin key.
    token: String,
    tenant: String,
}

impl Published {
    async fn new(cleanup: &Cleanup, document: Option<PackageDescription>) -> Self {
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

        crate::tenant_runner_cache::ensure_runner(&replica_b, &tenant)
            .await
            .expect("runner on replica B");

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
        build(&tenant, package_id, document).await;
        Self {
            replica_a,
            replica_b,
            token,
            tenant,
        }
    }

    async fn stop(&self) {
        for state in [&self.replica_a, &self.replica_b] {
            let _ = state.tenant_runners.shutdown_all().await;
            state.tenant_databases.evict(&self.tenant).await;
        }
    }

    async fn execute(&self, state: &AppState) -> (StatusCode, serde_json::Value) {
        send_request(
            build_router(state.clone()),
            request(
                "POST",
                format!("/v1/tenants/{}/workflows/{WORKFLOW}/execute", self.tenant),
                &self.token,
                Some(serde_json::json!({ "context": {} })),
            ),
        )
        .await
    }
}

/// A package is published through replica A, built, and in service: the
/// versions route shows it active, and replica A has loaded it. Replica B
/// has a runner for the tenant whose last pass was before the build. A run
/// asked for on replica B starts, as it does on replica A: B loads the
/// package from its stored document at the request.
#[tokio::test]
#[serial]
async fn a_run_asked_on_a_replica_that_has_not_loaded_the_package_starts() {
    let cleanup = Cleanup::new();
    let published = Published::new(&cleanup, Some(workflow_document())).await;
    let (replica_a, replica_b, tenant) = (
        &published.replica_a,
        &published.replica_b,
        &published.tenant,
    );

    // Replica A loads it: here a new runner, whose first pass runs at once,
    // stands for A's next timer pass.
    replica_a
        .tenant_runners
        .evict(tenant)
        .await
        .expect("stop A's runner");
    crate::tenant_runner_cache::ensure_runner(replica_a, tenant)
        .await
        .expect("runner on replica A");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !loaded_here(replica_a, tenant) {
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
            &published.token,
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
        !loaded_here(replica_b, tenant),
        "replica B loaded the package before the request; the test did not set up the gap"
    );

    let (on_a, on_a_body) = published.execute(replica_a).await;
    let (on_b, on_b_body) = published.execute(replica_b).await;
    let b_loaded_after = loaded_here(replica_b, tenant);
    published.stop().await;

    assert_eq!(on_a, StatusCode::ACCEPTED, "replica A: {on_a_body}");
    assert_eq!(
        on_b,
        StatusCode::ACCEPTED,
        "replica B, which had not loaded the package: {on_b_body}"
    );
    assert!(
        b_loaded_after,
        "replica B loaded the package at the request"
    );
}

/// A version is in service but cannot be loaded (here it has no metadata
/// document, so a metadata-only load refuses it). A run asked for answers
/// 404 `workflow_not_loaded` after the pass, not 400 `execution_failed`.
#[tokio::test]
#[serial]
async fn a_run_of_a_version_in_service_that_cannot_load_is_workflow_not_loaded() {
    let cleanup = Cleanup::new();
    let published = Published::new(&cleanup, None).await;
    let (status, body) = published.execute(&published.replica_b).await;
    published.stop().await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "workflow_not_loaded", "{body}");
}

/// A trigger whose workflow replica B has not loaded is fired by hand on
/// replica B: the workflow is loaded at the request and its run starts. The
/// answer counts it in `fired`.
#[tokio::test]
#[serial]
async fn a_trigger_fired_on_a_replica_that_has_not_loaded_its_workflow_fires_it() {
    let cleanup = Cleanup::new();
    let published = Published::new(&cleanup, Some(workflow_document())).await;
    let tenant = &published.tenant;
    let trigger = "t1312_hook";
    let mut row = cloacina::models::schedule::NewSchedule::trigger(
        trigger,
        WORKFLOW,
        std::time::Duration::from_secs(3600),
    );
    // Off, so no scheduler polls it: only the fire by hand runs it.
    row.enabled = Some(cloacina::database::universal_types::UniversalBool::new(
        false,
    ));
    DAL::new(tenant_database(tenant))
        .schedule()
        .create(row)
        .await
        .expect("trigger row");
    assert!(!loaded_here(&published.replica_b, tenant));

    let (status, body) = send_request(
        build_router(published.replica_b.clone()),
        request(
            "POST",
            format!("/v1/tenants/{tenant}/triggers/{trigger}/fire"),
            &published.token,
            Some(serde_json::json!({})),
        ),
    )
    .await;
    published.stop().await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fired"], 1, "{body}");
    assert_eq!(body["executions"][0]["workflow_name"], WORKFLOW, "{body}");
}

/// A computation graph in service that replica B has not loaded is read on
/// replica B with a key of its tenant: the graph is loaded at the request.
#[tokio::test]
#[serial]
async fn a_graph_read_on_a_replica_that_has_not_loaded_it_is_found() {
    let cleanup = Cleanup::new();
    let published = Published::new(&cleanup, Some(graph_document())).await;
    let tenant = &published.tenant;
    let key = create_tenant_api_key(&published.replica_b, tenant, "write").await;
    let loaded_before = published
        .replica_b
        .graph_scheduler
        .list_graphs()
        .await
        .iter()
        .any(|g| g.name == GRAPH);

    let (status, body) = send_request(
        build_router(published.replica_b.clone()),
        request("GET", format!("/v1/health/graphs/{GRAPH}"), &key, None),
    )
    .await;
    published.stop().await;

    assert!(!loaded_before, "replica B had the graph before the request");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], GRAPH, "{body}");
}
