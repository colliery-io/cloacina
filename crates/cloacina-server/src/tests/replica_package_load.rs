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

//! A request on a replica that did not load the package yet
//! (CLOACINA-T-1312). Two server states on one database stand for two replicas
//! behind a load balancer. Each has its own tenant runners, runtime and graph
//! scheduler. These tests need Postgres, like the other router tests of this
//! crate.

use super::support::{sql, tenant_database};
use super::*;
use cloacina::registry::RegistryDal;

use cloacina::dal::DAL;
use cloacina::registry::{PackageDescription, PackageLoadMode};

/// The package and workflow names of the Python fixture.
const PACKAGE: &str = "test-fixture-python";
pub(super) const WORKFLOW: &str = "test_fixture_python";

/// A replica as the server runs it. Its tenant runners load packages from
/// their metadata document into the runtime and the graph scheduler of this
/// state. Their reconcile timer is one hour. Thus in these tests a runner
/// loads at its start, and when a request asks it to load.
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

/// The metadata document of the workflow of the fixture, with one task, as a
/// compiler stores it.
pub(super) fn workflow_document() -> PackageDescription {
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

/// Marks the package as built, as the compiler of the tenant does. Stores
/// `document`, and what it says of the workflow, when there is one.
async fn build(tenant: &str, package_id: uuid::Uuid, document: Option<PackageDescription>) {
    let database = tenant_database(tenant);
    let registry = DAL::new(database.clone())
        .workflow_registry(cloacina::dal::PackageBlobStore::new(database));
    registry.claim_next_build().await.expect("claim the build");
    let built = match document {
        Some(document) => {
            registry
                .mark_build_success_described(
                    package_id,
                    Vec::new(),
                    &document,
                    Default::default(),
                    Vec::new(),
                    Vec::new(),
                )
                .await
        }
        None => registry.mark_build_success(package_id, Vec::new()).await,
    };
    built.expect("mark built");
}

/// Uploads a package to the tenant. Returns its id.
async fn upload(state: &AppState, token: &str, tenant: &str, package: &[u8]) -> uuid::Uuid {
    let (boundary, body) = multipart_file_body(package);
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
    let (status, body) = send_request(build_router(state.clone()), upload).await;
    assert_eq!(status, StatusCode::CREATED, "upload: {body}");
    uuid::Uuid::parse_str(body["package_id"].as_str().expect("package id")).expect("uuid")
}

/// Whether the runtime of the tenant on this replica has the workflow.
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

/// Two replicas, and a tenant that published a package through replica A.
/// Then the compiler built it. Replica B got its runner before the build, as
/// its runner pass makes one. Thus replica B did not load the package.
pub(super) struct Published {
    replica_a: AppState,
    pub(super) replica_b: AppState,
    /// An admin key.
    token: String,
    pub(super) tenant: String,
}

impl Published {
    pub(super) async fn new(cleanup: &Cleanup, document: Option<PackageDescription>) -> Self {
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
        let package_id = upload(&replica_a, &token, &tenant, &package).await;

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

    pub(super) async fn stop(&self) {
        for state in [&self.replica_a, &self.replica_b] {
            let _ = state.tenant_runners.shutdown_all().await;
            state.tenant_databases.evict(&self.tenant).await;
        }
    }

    /// Posts an empty object to a route of the tenant on replica B.
    pub(super) async fn post_to_b(&self, path: &str) -> (StatusCode, serde_json::Value) {
        send_request(
            build_router(self.replica_b.clone()),
            request(
                "POST",
                format!("/v1/tenants/{}/{path}", self.tenant),
                &self.token,
                Some(serde_json::json!({})),
            ),
        )
        .await
    }

    pub(super) async fn execute(&self, state: &AppState) -> (StatusCode, serde_json::Value) {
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

/// A tenant publishes a package through replica A. The compiler builds it, and
/// it is in service. The versions route shows it active, and replica A loaded it.
/// Replica B has a runner for the tenant whose last pass was before the
/// build. A run request on replica B starts the run, as on replica A. B loads
/// the package from its stored document at the request.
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

/// A version is in service, but the runner cannot load it. Here it has no
/// metadata document, so a load from metadata only refuses it. A run request
/// answers 404 `workflow_not_loaded` after the pass, not 400
/// `execution_failed`.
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

/// CLOACINA-T-1782: 0.15.0 stored the version in service, so it has no catalog
/// entry. A run request answers 404 `workflow_not_loaded` with the package, the
/// version and the step. Nobody can make the version active, and the lists of
/// the packages that need a new publish have it.
#[tokio::test]
#[serial]
async fn a_run_of_a_version_of_an_earlier_release_says_what_to_do() {
    let cleanup = Cleanup::new();
    let published = Published::new(&cleanup, Some(workflow_document())).await;
    let tenant = &published.tenant;
    sql(
        &published.replica_b,
        format!("DELETE FROM \"{tenant}\".catalog_versions"),
    )
    .await;
    let run = published.execute(&published.replica_b).await;
    let activate = published
        .post_to_b(&format!("workflows/{PACKAGE}/versions/1.0.0/activate"))
        .await;
    let get = async |path: String| {
        let request = request("GET", path, &published.token, None);
        send_request(build_router(published.replica_b.clone()), request).await
    };
    let list = get(format!("/v1/tenants/{tenant}/workflows")).await;
    let all = get("/v1/packages/needs-new-build".to_string()).await;
    published.stop().await;

    let cause = format!(
        "{PACKAGE} v1.0.0 is from a release before 0.16.0. Cloacina does not run it, and does \
         not take this version number again. Set a new version number in package.toml, pack the \
         package again and publish it."
    );
    assert_eq!(run.0, StatusCode::NOT_FOUND, "{}", run.1);
    assert_eq!(run.1["code"], "workflow_not_loaded", "{}", run.1);
    let text = run.1["error"].as_str().unwrap();
    assert!(text.contains(&cause), "{text}");
    assert_eq!(activate.0, StatusCode::CONFLICT, "{}", activate.1);
    assert_eq!(activate.1["code"], "version_from_old_release");
    assert_eq!(activate.1["error"], cause.as_str());

    let row = &list.1["items"][0];
    assert_eq!(row["needs_new_build"]["reason"], cause.as_str(), "{row}");
    assert_eq!(row["load_status"], "failed", "{row}");
    let rows = all.1["items"].as_array().unwrap();
    let row = rows.iter().find(|row| row["tenant_id"] == tenant.as_str());
    assert_eq!(row.unwrap()["reason"], cause.as_str(), "{}", all.1);
}

/// A person fires a trigger by hand on replica B, and replica B did not load
/// its workflow. Replica B loads the workflow at the request, and the run
/// starts. The answer counts it in `fired`.
#[tokio::test]
#[serial]
async fn a_trigger_fired_on_a_replica_that_has_not_loaded_its_workflow_fires_it() {
    let cleanup = Cleanup::new();
    let published = Published::new(&cleanup, Some(workflow_document())).await;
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
    DAL::new(tenant_database(&published.tenant))
        .schedule()
        .create(row)
        .await
        .expect("trigger row");
    assert!(!loaded_here(&published.replica_b, &published.tenant));

    let (status, body) = published
        .post_to_b(&format!("triggers/{trigger}/fire"))
        .await;
    published.stop().await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fired"], 1, "{body}");
    assert_eq!(body["executions"][0]["workflow_name"], WORKFLOW, "{body}");
}

/// Publishes a second package on the tenant: the workflow `subscriber`, which
/// subscribes to the trigger `trigger`. The trigger starts `primary` too.
/// Replica B loads the package with the next run request.
async fn publish_subscriber(published: &Published, subscriber: &str, trigger: &str, primary: &str) {
    let tenant = &published.tenant;
    let (package, package_name) = super::secret_binding_routes::fixture_of_this_run();
    let package_id = upload(&published.replica_a, &published.token, tenant, &package).await;
    let mut document = workflow_document();
    // The row of a Rust package takes the name of the workflow and the
    // triggers it subscribes to from the document.
    document.language = "rust".to_string();
    document.package_name = package_name;
    document.workflow_name = subscriber.to_string();
    document.tasks[0].namespaced_id_template =
        format!("{{tenant}}::{}::{subscriber}::only", document.package_name);
    document.workflow_triggers = vec![trigger.to_string()];
    // Each new year: only a fire by hand starts a run in these tests.
    document.triggers = serde_json::from_value(serde_json::json!([{
        "name": trigger,
        "workflow_name": primary,
        "package_name": document.package_name,
        "poll_interval": "1h",
        "cron_expression": "0 0 1 1 *",
    }]))
    .expect("trigger");
    build(tenant, package_id, Some(document)).await;
}

/// A person fires a trigger that starts two workflows (CLOACINA-T-1711). The
/// fire skips the paused one, starts the other and names the skipped one.
/// When both have a pause, the server refuses the fire and starts nothing.
#[tokio::test]
#[serial]
async fn a_trigger_fired_by_hand_starts_no_paused_workflow() {
    const SUBSCRIBER: &str = "t1711_subscriber";
    let trigger = "t1711_hook";
    let cleanup = Cleanup::new();
    let published = Published::new(&cleanup, Some(workflow_document())).await;
    let tenant = &published.tenant;
    publish_subscriber(&published, SUBSCRIBER, trigger, WORKFLOW).await;
    // Replica B loads both packages at this request, and the trigger.
    let (executed, body) = published.execute(&published.replica_b).await;
    assert_eq!(executed, StatusCode::ACCEPTED, "{body}");

    let fire = format!("triggers/{trigger}/fire");
    let (paused, _) = published
        .post_to_b(&format!("workflows/{SUBSCRIBER}/pause"))
        .await;
    let one_paused = published.post_to_b(&fire).await;
    published
        .post_to_b(&format!("workflows/{WORKFLOW}/pause"))
        .await;
    let both_paused = published.post_to_b(&fire).await;
    let runs = DAL::new(tenant_database(tenant))
        .workflow_execution()
        .list_recent(10)
        .await
        .expect("the runs");
    published
        .post_to_b(&format!("workflows/{SUBSCRIBER}/resume"))
        .await;
    let one_resumed = published.post_to_b(&fire).await;
    published.stop().await;

    assert_eq!(paused, StatusCode::OK);
    for ((status, body), started, skipped) in [
        (one_paused, WORKFLOW, SUBSCRIBER),
        (one_resumed, SUBSCRIBER, WORKFLOW),
    ] {
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["fired"], 1, "{body}");
        assert_eq!(body["executions"][0]["workflow_name"], started, "{body}");
        assert_eq!(
            body["skipped_paused"],
            serde_json::json!([skipped]),
            "{body}"
        );
    }
    let (status, body) = both_paused;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "workflow_paused", "{body}");
    let message = body["error"].as_str().expect("error");
    assert!(message.contains(WORKFLOW), "{message}");
    assert!(message.contains(SUBSCRIBER), "{message}");
    // One of the execute above, one of the first fire.
    assert_eq!(runs.len(), 2, "the refused fire started a run");
}

/// A person fires a trigger that starts two workflows, and this server cannot
/// load one of them (CLOACINA-T-1721). The fire starts the other, and the
/// answer names the one that did not start and why. When the other has a
/// pause, no workflow starts: the answer is an error that names both.
#[tokio::test]
#[serial]
async fn a_trigger_fired_by_hand_names_the_workflow_that_did_not_start() {
    const SUBSCRIBER: &str = "t1721_subscriber";
    const MISSING: &str = "t1721_missing";
    let trigger = "t1721_hook";
    let cleanup = Cleanup::new();
    let published = Published::new(&cleanup, Some(workflow_document())).await;
    publish_subscriber(&published, SUBSCRIBER, trigger, MISSING).await;
    // Replica B loads the package at this request, and the trigger.
    let (executed, body) = published.execute(&published.replica_b).await;
    assert_eq!(executed, StatusCode::ACCEPTED, "{body}");

    let fire = format!("triggers/{trigger}/fire");
    let one_started = published.post_to_b(&fire).await;
    let (paused, _) = published
        .post_to_b(&format!("workflows/{SUBSCRIBER}/pause"))
        .await;
    let none_started = published.post_to_b(&fire).await;
    let runs = DAL::new(tenant_database(&published.tenant))
        .workflow_execution()
        .list_recent(10)
        .await
        .expect("the runs");
    published.stop().await;

    let (status, body) = one_started;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fired"], 1, "{body}");
    assert_eq!(body["executions"][0]["workflow_name"], SUBSCRIBER, "{body}");
    assert_eq!(body["skipped_paused"], serde_json::json!([]), "{body}");
    assert_eq!(
        body["not_started"],
        serde_json::json!([{
            "workflow_name": MISSING,
            "code": "workflow_not_loaded",
            "error": format!("workflow '{MISSING}' is not loaded on this server"),
        }]),
        "{body}"
    );

    assert_eq!(paused, StatusCode::OK);
    let (status, body) = none_started;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "workflow_not_loaded", "{body}");
    let message = body["error"].as_str().expect("error");
    assert!(message.contains(SUBSCRIBER), "{message}");
    assert!(message.contains(MISSING), "{message}");
    // One of the execute above, one of the first fire.
    assert_eq!(runs.len(), 2, "the refused fire started a run");
}

/// A replica reads the stored metadata document of a package through the
/// `WorkflowRegistry` trait. This crate builds `cloacina` without the
/// `test-support` feature. Thus the call must reach the inherent method of
/// `WorkflowRegistryImpl`, not the trait method again, which overflowed the
/// stack (CLOACINA-T-1574).
#[tokio::test]
#[serial]
async fn the_registry_trait_reads_a_stored_package_description() {
    let state = test_state().await;
    let registry = DAL::new(state.database.clone())
        .workflow_registry(cloacina::dal::PackageBlobStore::new(state.database.clone()));
    let stored = cloacina::registry::WorkflowRegistry::get_package_description(
        &registry,
        uuid::Uuid::new_v4(),
    )
    .await
    .expect("read the description");
    assert!(stored.is_none(), "no row has this ID");
}
