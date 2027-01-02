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

//! A signed upload, end to end through the upload route (CLOACINA-A-0018,
//! CLOACINA-T-1780). The signature is the file `package.sig` of the archive.
//! The server stores the version in the catalog of the tenant. The reconciler
//! of the tenant verifies the signature at load.
//! These tests need Postgres, like the other router tests of this crate.
//!
//! Each test makes its own tenants (a schema each) and removes them. The test
//! makes each key.

use super::support::{cancel_packets, make_state_tenant, sql, task_on_agent, tenant_database};
use super::*;
use cloacina::registry::RegistryDal;

use cloacina::cloacina_workflow_plugin::{fidius_core, unpack_limit};
use cloacina::crypto::{GeneratedKeypair, generate_signing_keypair};
use cloacina::dal::DAL;
use cloacina::registry::reconciler::RegistryReconciler;
use cloacina::registry::traits::WorkflowRegistry;
use cloacina::security::{AuthorTrust, DbKeyManager, KeyManager, tenant_org_id};
use diesel::prelude::*;

/// The name of each trusted key that these tests add.
const KEY_NAME: &str = "t1062-test-key";

/// A real package archive: the upload registers it.
fn package_bytes() -> Vec<u8> {
    std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture")
}

/// A state that requires signatures or not, with `server_org` as the
/// verification org of the server, or with none.
async fn state_with(require: bool, server_org: Option<cloacina::UniversalUuid>) -> AppState {
    let mut state = test_state().await;
    state.security_config = SecurityConfig {
        require_signatures: require,
        verification_org_id: server_org,
        ..SecurityConfig::default()
    };
    state
}

/// Stops the tenant runners of the state, revokes nothing, and removes the
/// tenants with their trusted keys.
async fn clean_up(state: &AppState, tenants: &[&String]) {
    let _ = state.tenant_runners.shutdown_all().await;
    let admin = cloacina::database::DatabaseAdmin::new(state.database.clone());
    for tenant in tenants {
        state.tenant_databases.evict(tenant).await;
        let _ = admin.remove_tenant(tenant, tenant).await;
    }
}

/// The package of `archive` with changes that `change` makes in its folder.
pub(super) fn repack(archive: &[u8], change: impl FnOnce(&std::path::Path)) -> Vec<u8> {
    let work = tempfile::tempdir().expect("temp dir");
    let path = work.path().join("in.cloacina");
    std::fs::write(&path, archive).expect("write the archive");
    let source = unpack_limit::unpack_package(&path, work.path()).expect("unpack");
    change(&source);
    let out = work.path().join("out.cloacina");
    fidius_core::package::pack_package(&source, Some(&out)).expect("pack");
    std::fs::read(&out).expect("read the archive")
}

/// The same package with the signature of `keypair`, as `cloacinactl package
/// pack --sign` writes it.
pub(super) fn sign(archive: &[u8], keypair: &GeneratedKeypair) -> Vec<u8> {
    repack(archive, |source| {
        let digest = fidius_core::package::package_digest(source).expect("digest");
        let signature = cloacina::crypto::sign_package(&digest, &keypair.private_key);
        std::fs::write(source.join("package.sig"), signature.expect("sign")).expect("write");
    })
}

/// The tenant trusts the key, through the route. Returns the key id.
async fn trust(state: &AppState, tenant: &str, token: &str, keypair: &GeneratedKeypair) -> String {
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{tenant}/trusted-keys"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "name": KEY_NAME,
                "public_key": hex::encode(&keypair.public_key),
            })
            .to_string(),
        ))
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::CREATED, "body: {body:?}");
    body["id"].as_str().expect("id").to_string()
}

/// The tenant revokes the key, through the route.
async fn revoke(state: &AppState, tenant: &str, token: &str, key_id: &str) {
    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/{tenant}/trusted-keys/{key_id}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
}

async fn upload(
    state: &AppState,
    tenant: &str,
    token: &str,
    bytes: &[u8],
) -> (StatusCode, serde_json::Value) {
    upload_with_field(state, tenant, token, bytes, None).await
}

/// An upload that can also have the field `signature` of an earlier client.
async fn upload_with_field(
    state: &AppState,
    tenant: &str,
    token: &str,
    bytes: &[u8],
    signature: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let (boundary, body) = multipart_upload_body(bytes, signature);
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

/// The author signature of each version in the catalog of a tenant.
async fn stored_signatures(tenant: &str) -> Vec<Option<Vec<u8>>> {
    use cloacina::database::schema::unified::catalog_versions;
    use cloacina::database::universal_types::UniversalBinary;

    let conn = tenant_database(tenant).get_postgres_connection().await;
    conn.expect("connection")
        .interact(|conn| {
            catalog_versions::table
                .select(catalog_versions::author_signature)
                .load::<Option<UniversalBinary>>(conn)
        })
        .await
        .expect("interact")
        .expect("read the versions")
        .into_iter()
        .map(|signature| signature.map(UniversalBinary::into_inner))
        .collect()
}

/// The file `package.sig` of an archive.
fn signature_of(archive: &[u8]) -> Option<Vec<u8>> {
    let mut signature = None;
    repack(archive, |source| {
        signature = std::fs::read(source.join("package.sig")).ok();
    });
    signature
}

fn refused(answer: &(StatusCode, serde_json::Value), status: StatusCode, code: &str) -> bool {
    answer.0 == status && answer.1["code"] == code
}

// ----- the upload route -----

/// With signatures required, the server accepts an upload that a trusted key
/// of the tenant signed. The catalog of the tenant has the signature. The
/// audit row names the signer.
#[tokio::test]
#[serial]
async fn a_signed_upload_by_a_key_of_the_tenant_is_accepted() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "ok").await;
    let org = tenant_org_id(&tenant);
    let keypair = generate_signing_keypair();
    trust(&state, &tenant, &token, &keypair).await;

    let bytes = package_bytes();
    let signed = sign(&bytes, &keypair);
    let answer = upload(&state, &tenant, &token, &signed).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    let package_id = answer.1["package_id"].as_str().expect("package id");

    assert_eq!(stored_signatures(&tenant).await, [signature_of(&signed)]);

    // The audit row of the upload names the signer and the org that trusts it.
    let req = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/tenants/{tenant}/audit?limit=200"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, audit) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::OK, "body: {audit:?}");
    let rows = audit["items"].as_array().cloned().unwrap_or_default();
    let row = rows
        .iter()
        .find(|r| r["action"] == "package.upload" && r["target"] == package_id)
        .unwrap_or_else(|| panic!("no upload row: {rows:?}"));
    assert_eq!(
        row["detail"]["signer_fingerprint"],
        keypair.fingerprint.as_str()
    );
    assert_eq!(row["detail"]["signer_trusted_by_org"], org.to_string());

    // The same bytes again change nothing.
    let again = upload(&state, &tenant, &token, &signed).await;
    assert_eq!(again, answer);
    assert_eq!(stored_signatures(&tenant).await.len(), 1);

    clean_up(&state, &[&tenant]).await;
}

/// CLOACINA-T-1152: the server stores a signed upload after the runner of the
/// tenant stopped (a server shutdown, or a tenant made again). The stop of the
/// runner closed the pool that the routes of the tenant use. Before this fix,
/// the upload answered 500 "store package signature failed".
#[tokio::test]
#[serial]
async fn a_signed_upload_after_the_tenant_runner_stops_is_stored() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "stopped").await;
    let keypair = generate_signing_keypair();
    trust(&state, &tenant, &token, &keypair).await;
    let bytes = package_bytes();
    let signed = sign(&bytes, &keypair);

    let answer = upload(&state, &tenant, &token, &signed).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    assert!(state.tenant_runners.contains(&tenant).await);
    let stopped = state.tenant_runners.shutdown_all().await;
    assert!(stopped.values().all(|r| r.is_ok()), "{stopped:?}");

    let answer = upload(&state, &tenant, &token, &signed).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    assert_eq!(stored_signatures(&tenant).await.len(), 1);

    clean_up(&state, &[&tenant]).await;
}

/// With signatures required, the server refuses each upload that must not
/// pass with its own code. None of them stores a row.
#[tokio::test]
#[serial]
async fn each_refused_upload_has_its_own_code() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "refuse").await;
    let trusted = generate_signing_keypair();
    trust(&state, &tenant, &token, &trusted).await;
    let bytes = package_bytes();

    // No signature.
    let answer = upload(&state, &tenant, &token, &bytes).await;
    assert!(
        refused(&answer, StatusCode::FORBIDDEN, "signature_required"),
        "{answer:?}"
    );

    // Signed by a key nobody trusts.
    let stranger = generate_signing_keypair();
    let answer = upload(&state, &tenant, &token, &sign(&bytes, &stranger)).await;
    assert!(
        refused(&answer, StatusCode::FORBIDDEN, "untrusted_signer"),
        "{answer:?}"
    );

    // Signed by a key that only another tenant trusts: the same answer as
    // for a key nobody trusts.
    let other_tenant = format!("t1062_other_{}", uuid::Uuid::new_v4().simple());
    let others_key = generate_signing_keypair();
    trust(&state, &other_tenant, &token, &others_key).await;
    let answer = upload(&state, &tenant, &token, &sign(&bytes, &others_key)).await;
    assert!(
        refused(&answer, StatusCode::FORBIDDEN, "untrusted_signer"),
        "{answer:?}"
    );

    // The signature of the trusted key in an archive with other files.
    let changed = repack(&sign(&bytes, &trusted), |source| {
        std::fs::write(source.join("added.txt"), "x").expect("add a file");
    });
    let answer = upload(&state, &tenant, &token, &changed).await;
    assert!(
        refused(&answer, StatusCode::FORBIDDEN, "untrusted_signer"),
        "{answer:?}"
    );

    // A file `package.sig` that is no signature.
    let malformed = repack(&bytes, |source| {
        std::fs::write(source.join("package.sig"), "not a signature").expect("write");
    });
    let answer = upload(&state, &tenant, &token, &malformed).await;
    assert!(
        refused(&answer, StatusCode::BAD_REQUEST, "malformed_signature"),
        "{answer:?}"
    );

    // The field of `cloacinactl` before 0.16.0, also with a good archive.
    let signed = sign(&bytes, &trusted);
    let answer = upload_with_field(&state, &tenant, &token, &signed, Some("{}")).await;
    assert!(
        refused(&answer, StatusCode::BAD_REQUEST, "signature_field_removed"),
        "{answer:?}"
    );
    let text = answer.1["error"].as_str().expect("error");
    assert!(text.contains("`cloacinactl` 0.16.0"), "{text}");

    // A version that is not semver.
    let version = repack(&bytes, |source| set_version(source, "2026.1"));
    let answer = upload(&state, &tenant, &token, &sign(&version, &trusted)).await;
    assert!(
        refused(&answer, StatusCode::BAD_REQUEST, "version_not_semver"),
        "{answer:?}"
    );
    let text = answer.1["error"].as_str().expect("error");
    assert!(text.contains("2026.1"), "{text}");

    // Signed by a key the tenant revoked.
    let revoked = generate_signing_keypair();
    let revoked_id = trust(&state, &tenant, &token, &revoked).await;
    revoke(&state, &tenant, &token, &revoked_id).await;
    let answer = upload(&state, &tenant, &token, &sign(&bytes, &revoked)).await;
    assert!(
        refused(&answer, StatusCode::FORBIDDEN, "signer_revoked"),
        "{answer:?}"
    );

    // None of them stored a version.
    assert!(stored_signatures(&tenant).await.is_empty());

    // The trusted key still passes.
    let answer = upload(&state, &tenant, &token, &sign(&bytes, &trusted)).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);

    clean_up(&state, &[&tenant]).await;
}

/// The packages that the list route shows for a tenant.
async fn package_names(state: &AppState, tenant: &str, token: &str) -> Vec<String> {
    let req = axum::http::Request::builder()
        .method("GET")
        .uri(format!(
            "/v1/tenants/{tenant}/workflows?include_unbuilt=true"
        ))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let items = body["items"].as_array().expect("items");
    let name = |item: &serde_json::Value| item["package_name"].as_str().unwrap().to_string();
    items.iter().map(name).collect()
}

/// Two tenants upload the same package, each signed by its own key. Each tenant
/// has its own catalog, and sees no version of the other one. One tenant does
/// not accept the signature of the other tenant.
#[tokio::test]
#[serial]
async fn each_tenant_has_its_own_catalog() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let first = make_state_tenant(&cleanup, &state, "t1062", "one").await;
    let second = make_state_tenant(&cleanup, &state, "t1062", "two").await;
    let first_key = generate_signing_keypair();
    let second_key = generate_signing_keypair();
    trust(&state, &first, &token, &first_key).await;
    trust(&state, &second, &token, &second_key).await;
    let bytes = package_bytes();

    // The first tenant's signature is no use to the second tenant.
    let first_archive = sign(&bytes, &first_key);
    let answer = upload(&state, &second, &token, &first_archive).await;
    assert!(
        refused(&answer, StatusCode::FORBIDDEN, "untrusted_signer"),
        "{answer:?}"
    );

    let answer = upload(&state, &first, &token, &first_archive).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    // The upload of the first tenant gave the second tenant nothing.
    assert!(stored_signatures(&second).await.is_empty());
    assert!(package_names(&state, &second, &token).await.is_empty());
    assert_eq!(package_names(&state, &first, &token).await.len(), 1);
    let answer = upload(&state, &second, &token, &bytes).await;
    assert!(
        refused(&answer, StatusCode::FORBIDDEN, "signature_required"),
        "{answer:?}"
    );

    let answer = upload(&state, &second, &token, &sign(&bytes, &second_key)).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);

    for (tenant, key) in [(&first, &first_key), (&second, &second_key)] {
        let signed = sign(&bytes, key);
        assert_eq!(stored_signatures(tenant).await, [signature_of(&signed)]);
    }

    clean_up(&state, &[&first, &second]).await;
}

/// The fallback to the verification org of the server. A key of the
/// verification org signs for each tenant. A key that the tenant revoked, but that is live in the verification
/// org, still passes. When the verification org revokes the key, the server
/// refuses it.
#[tokio::test]
#[serial]
async fn a_key_of_the_server_org_signs_for_a_tenant() {
    let server_org = cloacina::UniversalUuid::new_v4();
    let state = state_with(true, Some(server_org)).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "srv").await;
    let keypair = generate_signing_keypair();
    let km = DbKeyManager::new(DAL::new(state.database.clone()));
    let server_key = km
        .trust_public_key(server_org, &keypair.public_key, Some(KEY_NAME))
        .await
        .expect("trust the key in the server org");

    let bytes = package_bytes();
    let signed = sign(&bytes, &keypair);
    let answer = upload(&state, &tenant, &token, &signed).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);

    // The tenant trusts the same key and revokes it. The server org still holds
    // it live.
    let tenant_key = trust(&state, &tenant, &token, &keypair).await;
    revoke(&state, &tenant, &token, &tenant_key).await;
    let later = sign(&later_version_bytes(), &keypair);
    let answer = upload(&state, &tenant, &token, &later).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);

    // Revoked in the server org too: refused.
    km.revoke_trusted_key(server_org, server_key.id)
        .await
        .expect("revoke in the server org");
    let answer = upload(&state, &tenant, &token, &later).await;
    assert!(
        refused(&answer, StatusCode::FORBIDDEN, "signer_revoked"),
        "{answer:?}"
    );

    clean_up(&state, &[&tenant]).await;
}

/// With signatures not required, an upload with no signature works as before.
/// The server still checks a signature that the archive has. It stores a good
/// one and refuses a bad one.
#[tokio::test]
#[serial]
async fn with_signatures_off_an_unsigned_upload_passes_and_a_signature_is_checked() {
    let state = state_with(false, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let unsigned = make_state_tenant(&cleanup, &state, "t1062", "off_a").await;
    let signed_in = make_state_tenant(&cleanup, &state, "t1062", "off_b").await;
    let bytes = package_bytes();

    let answer = upload(&state, &unsigned, &token, &bytes).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    assert_eq!(stored_signatures(&unsigned).await, [None]);

    // The signature of a key the tenant does not trust: refused.
    let keypair = generate_signing_keypair();
    let signed = sign(&bytes, &keypair);
    let answer = upload(&state, &signed_in, &token, &signed).await;
    assert!(
        refused(&answer, StatusCode::FORBIDDEN, "untrusted_signer"),
        "{answer:?}"
    );

    // Trusted: accepted, and the signature is stored.
    trust(&state, &signed_in, &token, &keypair).await;
    let answer = upload(&state, &signed_in, &token, &signed).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    assert_eq!(stored_signatures(&signed_in).await, [signature_of(&signed)]);

    clean_up(&state, &[&unsigned, &signed_in]).await;
}

// ----- the load check -----

/// The reconciler of the runner of a tenant, as the server sets it up. It has
/// the config of `runner_config_for_tenant_cache` for the tenant, on the
/// schema of the tenant. Each call makes a new one, as after a restart.
fn tenant_reconciler(
    state: &AppState,
    tenant: &str,
    server_org: Option<cloacina::UniversalUuid>,
) -> RegistryReconciler {
    let mut config = runner_config_for_tenant_cache(
        None,
        "default",
        true,
        server_org.map(|o| o.0),
        Some(state.database.clone()),
        Default::default(),
        Default::default(),
    );
    config.set_tenant_id(tenant);
    let database = tenant_database(tenant);
    let registry: Arc<dyn WorkflowRegistry> = Arc::new(
        DAL::new(database.clone())
            .workflow_registry(cloacina::dal::PackageBlobStore::new(database)),
    );
    let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    RegistryReconciler::new(registry, config.reconciler_config(), shutdown_rx)
        .expect("reconciler")
        .with_runtime(Arc::new(cloacina::Runtime::empty()))
}

/// Marks the package as built, as the compiler does, with the trusted keys of
/// the tenant. Then the reconciler loads it. A package with no signature passes
/// here: the tests of the load check need it.
async fn mark_built(state: &AppState, tenant: &str, package_id: uuid::Uuid) {
    let database = tenant_database(tenant);
    let config = SecurityConfig {
        require_signatures: false,
        ..state.security_config.clone()
    };
    let registry = DAL::new(database.clone())
        .workflow_registry(cloacina::dal::PackageBlobStore::new(database))
        .author_trust(AuthorTrust::of_tenant(
            tenant,
            state.database.clone(),
            &config,
        ));
    registry.claim_next_build().await.expect("claim the build");
    registry
        .mark_build_success(package_id, Vec::new())
        .await
        .expect("mark built");
}

/// The failure of the load check in a reconcile result, if there is one.
fn load_check_failure(result: &cloacina::registry::ReconcileResult) -> Option<String> {
    result
        .packages_failed
        .iter()
        .map(|(_, message)| message.clone())
        .find(|message| message.contains("load check"))
}

/// A package uploaded with a signature to a tenant that requires signatures
/// passes the load check of the reconciler of the tenant. After the tenant
/// revokes the key of the signer, a restarted reconciler refuses the package.
///
/// The fixture is a Python package, and this test process has no Python
/// runtime. Thus the load stops after the signature check, at the step that
/// needs the runtime. That failure comes after the check: it proves that the
/// check let the package through.
#[tokio::test]
#[serial]
async fn a_signed_package_passes_the_load_check_and_is_refused_after_a_revoke_and_a_restart() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "load").await;
    let keypair = generate_signing_keypair();
    let key_id = trust(&state, &tenant, &token, &keypair).await;

    let bytes = package_bytes();
    let answer = upload(&state, &tenant, &token, &sign(&bytes, &keypair)).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    let package_id =
        uuid::Uuid::parse_str(answer.1["package_id"].as_str().expect("package id")).expect("uuid");
    // The upload started the tenant's runner. Stop it: the test drives its
    // own reconciler, with the same config.
    let _ = state.tenant_runners.shutdown_all().await;
    mark_built(&state, &tenant, package_id).await;

    let result = tenant_reconciler(&state, &tenant, None)
        .reconcile()
        .await
        .expect("reconcile");
    assert!(
        load_check_failure(&result).is_none(),
        "the load check refused the signed package: {:?}",
        result.packages_failed
    );
    // Past the check: loaded, or stopped at the step that needs the Python
    // runtime this process does not have.
    let past_the_check = result.packages_loaded == vec![package_id]
        || result
            .packages_failed
            .iter()
            .all(|(id, message)| *id == package_id && message.contains("no PythonRuntime"));
    assert!(past_the_check, "{result:?}");

    // The revoke. A reconciler that starts after it (a restart) refuses the
    // version for good, before its load (CLOACINA-T-1745).
    revoke(&state, &tenant, &token, &key_id).await;
    let result = tenant_reconciler(&state, &tenant, None)
        .reconcile()
        .await
        .expect("reconcile after the revoke");
    assert!(result.packages_loaded.is_empty(), "{result:?}");
    let (status, error) = build_state(&tenant, package_id).await;
    assert_eq!(status, "failed");
    let error = error.expect("build error");
    assert!(error.contains("revoked_signer"), "{error}");

    clean_up(&state, &[&tenant]).await;
}

// ----- a revoke while the package is loaded (CLOACINA-T-1119) -----

/// The workflow name of the document that these tests store.
const T1119_WORKFLOW: &str = "t1119_workflow";

/// The reconciler of the runner of a tenant that loads packages from their
/// metadata document, as the server runs it, and its runtime. One per replica:
/// each replica has its own runtime and its own loaded packages.
fn replica(
    state: &AppState,
    tenant: &str,
    server_org: Option<cloacina::UniversalUuid>,
) -> (RegistryReconciler, Arc<cloacina::Runtime>) {
    replica_with(state, tenant, server_org, true, None)
}

/// The dispatcher of the runner of a tenant, which sends its tasks to agents.
/// It has no executor yet.
fn fleet_dispatcher(tenant: &str) -> Arc<cloacina::dispatcher::DefaultDispatcher> {
    let dal = DAL::new(tenant_database(tenant));
    Arc::new(cloacina::dispatcher::DefaultDispatcher::new(dal, "fleet"))
}

/// The dispatchers of the replicas. The registry of a replica has a weak
/// reference, and a server has the strong one in its runner.
static DISPATCHERS: std::sync::Mutex<Vec<Arc<dyn cloacina::dispatcher::Dispatcher>>> =
    std::sync::Mutex::new(Vec::new());

/// Gives the dispatcher its fleet executor, as the start of the server does.
fn register_fleet(
    state: &AppState,
    tenant: &str,
    dispatcher: &cloacina::dispatcher::DefaultDispatcher,
) {
    use cloacina::dispatcher::Dispatcher;
    let dal = DAL::new(tenant_database(tenant));
    let executor = crate::fleet_executor::FleetExecutor::new(
        dal.clone(),
        DAL::new(state.database.clone()),
        state.agent_registry.clone(),
        state.fleet_coordinator.clone(),
        state.delivery_wake.clone(),
        cloacina::executor::TaskResultHandler::new(
            dal,
            Default::default(),
            Default::default(),
            None,
        ),
        Arc::new(cloacina::Runtime::empty()),
    );
    dispatcher.register_executor("fleet", Arc::new(executor));
}

/// [`replica`] with signatures required or not, and a cron registrar.
fn replica_with(
    state: &AppState,
    tenant: &str,
    server_org: Option<cloacina::UniversalUuid>,
    require_signatures: bool,
    registrar: Option<Arc<dyn cloacina::registry::CronWorkflowRegistrar>>,
) -> (RegistryReconciler, Arc<cloacina::Runtime>) {
    let dispatcher = fleet_dispatcher(tenant);
    register_fleet(state, tenant, &dispatcher);
    replica_on(
        state,
        tenant,
        server_org,
        require_signatures,
        registrar,
        dispatcher,
    )
}

/// [`replica_with`] on the given dispatcher.
fn replica_on(
    state: &AppState,
    tenant: &str,
    server_org: Option<cloacina::UniversalUuid>,
    require_signatures: bool,
    registrar: Option<Arc<dyn cloacina::registry::CronWorkflowRegistrar>>,
    dispatcher: Arc<cloacina::dispatcher::DefaultDispatcher>,
) -> (RegistryReconciler, Arc<cloacina::Runtime>) {
    let mut config = runner_config_for_tenant_cache(
        None,
        "default",
        require_signatures,
        server_org.map(|o| o.0),
        Some(state.database.clone()),
        Default::default(),
        cloacina::registry::PackageLoadMode::MetadataOnly,
    );
    config.set_tenant_id(tenant);
    let dispatcher: Arc<dyn cloacina::dispatcher::Dispatcher> = dispatcher;
    DISPATCHERS.lock().unwrap().push(dispatcher.clone());
    let database = tenant_database(tenant);
    let registry: Arc<dyn WorkflowRegistry> = Arc::new(
        DAL::new(database.clone())
            .workflow_registry(cloacina::dal::PackageBlobStore::new(database))
            .with_dispatcher(Some(&dispatcher)),
    );
    let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let runtime = Arc::new(cloacina::Runtime::empty());
    let mut reconciler = RegistryReconciler::new(registry, config.reconciler_config(), shutdown_rx)
        .expect("reconciler")
        .with_runtime(runtime.clone());
    if let Some(registrar) = registrar {
        reconciler.set_cron_registrar(registrar);
    }
    (reconciler, runtime)
}

/// A cron registrar that keeps its schedules in memory.
#[derive(Default)]
struct Schedules {
    live: std::sync::Mutex<std::collections::HashSet<String>>,
}

#[async_trait::async_trait]
impl cloacina::registry::CronWorkflowRegistrar for Schedules {
    async fn register_cron_workflow(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        _timezone: &str,
    ) -> Result<String, String> {
        let id = format!("{workflow_name}:{cron_expression}");
        self.live.lock().unwrap().insert(id.clone());
        Ok(id)
    }
    async fn unregister_cron_workflow(&self, schedule_id: &str) -> Result<(), String> {
        self.live.lock().unwrap().remove(schedule_id);
        Ok(())
    }
}

/// An execution of the package that did not end, pinned to the version as a
/// dispatch pins it. Returns its id.
async fn running_execution(tenant: &str, package_name: &str) -> cloacina::UniversalUuid {
    let dal = DAL::new(tenant_database(tenant));
    let execution = dal
        .workflow_execution()
        .create(cloacina::models::workflow_execution::NewWorkflowExecution {
            workflow_name: T1119_WORKFLOW.to_string(),
            workflow_version: "1".to_string(),
            status: "Running".to_string(),
            context_id: None,
        })
        .await
        .expect("execution");
    dal.workflow_packages()
        .resolve_dispatch_for_execution(execution.id, package_name, None)
        .await
        .expect("pin")
        .expect("an active version");
    execution.id
}

/// The name of a package row in the schema of the tenant.
async fn package_name_of(tenant: &str, package_id: uuid::Uuid) -> String {
    let database = tenant_database(tenant);
    let registry = DAL::new(database.clone())
        .workflow_registry(cloacina::dal::PackageBlobStore::new(database));
    registry
        .inspect_package_by_id(package_id)
        .await
        .expect("read")
        .expect("row")
        .metadata
        .package_name
}

/// The metadata document of a package with one task, as a compiler stores it.
fn t1119_document() -> cloacina::registry::PackageDescription {
    let task = serde_json::json!({
        "index": 0,
        "id": "only",
        "namespaced_id_template": format!("{{tenant}}::pkg::{T1119_WORKFLOW}::only"),
        "dependencies": [],
        "trigger_rules": { "type": "Always" },
        "retry_policy": serde_json::to_value(cloacina::retry::RetryPolicy::default()).unwrap(),
    });
    serde_json::from_value(serde_json::json!({
        "format_version": cloacina::registry::PACKAGE_DESCRIPTION_VERSION,
        "language": "python",
        "described_by": "test",
        "package_name": "pkg",
        "workflow_name": T1119_WORKFLOW,
        "tasks": [task],
        "triggers": [{
            "name": "t1119_nightly",
            "workflow_name": T1119_WORKFLOW,
            "package_name": "pkg",
            "poll_interval": "60s",
            "cron_expression": "0 2 * * *",
            "allow_concurrent": false,
            "timezone": "UTC",
        }],
    }))
    .expect("document")
}

/// Marks the package as built and stores its document, as the compiler does.
async fn mark_built_described(state: &AppState, tenant: &str, package_id: uuid::Uuid) {
    mark_built(state, tenant, package_id).await;
    let database = tenant_database(tenant);
    let registry = DAL::new(database.clone())
        .workflow_registry(cloacina::dal::PackageBlobStore::new(database));
    assert!(
        registry
            .store_package_description(package_id, &t1119_document())
            .await
            .expect("store the document"),
        "the row is not built"
    );
}

/// Uploads the fixture signed by `keypair`, and marks it as built and
/// described. Returns the package id. The upload starts the runner of the
/// tenant. The test stops that runner, so only the replicas of the test run.
async fn upload_signed_described(
    state: &AppState,
    tenant: &str,
    token: &str,
    keypair: &GeneratedKeypair,
) -> uuid::Uuid {
    let bytes = package_bytes();
    let answer = upload(state, tenant, token, &sign(&bytes, keypair)).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    let package_id =
        uuid::Uuid::parse_str(answer.1["package_id"].as_str().expect("package id")).expect("uuid");
    let _ = state.tenant_runners.shutdown_all().await;
    mark_built_described(state, tenant, package_id).await;
    package_id
}

/// The build status and build error of a package row in the schema of the
/// tenant.
async fn build_state(tenant: &str, package_id: uuid::Uuid) -> (String, Option<String>) {
    let database = tenant_database(tenant);
    let registry = DAL::new(database.clone())
        .workflow_registry(cloacina::dal::PackageBlobStore::new(database));
    let row = registry
        .inspect_package_by_id(package_id)
        .await
        .expect("read the row")
        .expect("row");
    (row.build_status, row.build_error)
}

/// The `package.signer_revoked` audit rows of the tenant.
async fn signer_revoked_rows(state: &AppState, tenant: &str) -> Vec<serde_json::Value> {
    audit_rows(state, tenant, "package.signer_revoked").await
}

/// The audit rows of the tenant with this action.
async fn audit_rows(state: &AppState, tenant: &str, action: &str) -> Vec<serde_json::Value> {
    DAL::new(state.database.clone())
        .audit_events()
        .list(cloacina::dal::unified::audit_events::AuditEventFilter {
            tenant_id: Some(tenant.to_string()),
            action: Some(action.to_string()),
            ..Default::default()
        })
        .await
        .expect("audit rows")
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "target": r.target,
                "detail": r.detail,
            })
        })
        .collect()
}

/// Two replicas of a tenant load a signed package. The tenant revokes the key
/// of the signer. At the next pass of each replica, with no restart, the
/// package starts no new run. No runtime has its workflow now. The row is
/// `failed` with the fingerprint of the key, and one audit row records the
/// refusal.
#[tokio::test]
#[serial]
async fn a_revoked_keys_package_starts_no_new_run_on_any_replica() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "revoke").await;
    let keypair = generate_signing_keypair();
    let key_id = trust(&state, &tenant, &token, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;

    let (first, first_runtime) = replica(&state, &tenant, None);
    let (second, second_runtime) = replica(&state, &tenant, None);
    for (reconciler, runtime) in [(&first, &first_runtime), (&second, &second_runtime)] {
        let result = reconciler.reconcile().await.expect("reconcile");
        assert_eq!(result.packages_loaded, vec![package_id], "{result:?}");
        assert!(runtime.get_workflow(T1119_WORKFLOW).is_some());
    }

    revoke(&state, &tenant, &token, &key_id).await;
    let started = std::time::Instant::now();
    for (reconciler, runtime) in [(&first, &first_runtime), (&second, &second_runtime)] {
        let result = reconciler
            .reconcile()
            .await
            .expect("reconcile after the revoke");
        assert!(
            runtime.get_workflow(T1119_WORKFLOW).is_none(),
            "a replica can still start a run of the package: {result:?}"
        );
        assert_eq!(reconciler.get_status().await.packages_loaded, 0);
    }
    // One pass of each replica: well inside the stated bound of two passes.
    assert!(started.elapsed() < std::time::Duration::from_secs(10));

    let (status, error) = build_state(&tenant, package_id).await;
    assert_eq!(status, "failed");
    let error = error.expect("build error");
    assert!(error.contains(&keypair.fingerprint), "{error}");

    let rows = signer_revoked_rows(&state, &tenant).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["target"], package_id.to_string());
    assert_eq!(
        rows[0]["detail"]["fingerprint"],
        keypair.fingerprint.as_str()
    );

    // A later pass changes nothing more.
    let result = first.reconcile().await.expect("reconcile");
    assert!(result.packages_loaded.is_empty(), "{result:?}");
    assert_eq!(signer_revoked_rows(&state, &tenant).await.len(), 1);

    clean_up(&state, &[&tenant]).await;
}

/// The replica cancels the runs of the refused version that did not end. The
/// error of each run holds the fingerprint of the key. The schedule of the
/// package goes away with the unload.
#[tokio::test]
#[serial]
async fn runs_in_flight_are_cancelled_and_the_schedule_goes_with_the_refusal() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "inflight").await;
    let keypair = generate_signing_keypair();
    let key_id = trust(&state, &tenant, &token, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;
    let package_name = package_name_of(&tenant, package_id).await;

    let schedules = Arc::new(Schedules::default());
    let (reconciler, _runtime) = replica_with(&state, &tenant, None, true, Some(schedules.clone()));
    let result = reconciler.reconcile().await.expect("reconcile");
    assert_eq!(result.packages_loaded, vec![package_id], "{result:?}");
    assert_eq!(schedules.live.lock().unwrap().len(), 1);

    let pinned = running_execution(&tenant, &package_name).await;
    // A run whose first task was not sent yet: no pin.
    let unpinned = DAL::new(tenant_database(&tenant))
        .workflow_execution()
        .create(cloacina::models::workflow_execution::NewWorkflowExecution {
            workflow_name: T1119_WORKFLOW.to_string(),
            workflow_version: "1".to_string(),
            status: "Pending".to_string(),
            context_id: None,
        })
        .await
        .expect("execution")
        .id;

    revoke(&state, &tenant, &token, &key_id).await;
    reconciler
        .reconcile()
        .await
        .expect("reconcile after the revoke");

    let dal = DAL::new(tenant_database(&tenant));
    for id in [pinned, unpinned] {
        let execution = dal.workflow_execution().get_by_id(id).await.expect("run");
        assert_eq!(execution.status, "Cancelled");
        let error = execution.error_details.expect("error");
        assert!(error.contains(&keypair.fingerprint), "{error}");
    }
    assert!(
        schedules.live.lock().unwrap().is_empty(),
        "the schedule stayed"
    );
    let rows = signer_revoked_rows(&state, &tenant).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["detail"]["cancelled_runs"], 2);

    clean_up(&state, &[&tenant]).await;
}

/// A run of the workflow that no package version has a pin on yet.
async fn unpinned_execution(tenant: &str) -> cloacina::UniversalUuid {
    DAL::new(tenant_database(tenant))
        .workflow_execution()
        .create(cloacina::models::workflow_execution::NewWorkflowExecution {
            workflow_name: T1119_WORKFLOW.to_string(),
            workflow_version: "1".to_string(),
            status: "Pending".to_string(),
            context_id: None,
        })
        .await
        .expect("execution")
        .id
}

async fn run_status(tenant: &str, id: cloacina::UniversalUuid) -> String {
    DAL::new(tenant_database(tenant))
        .workflow_execution()
        .get_by_id(id)
        .await
        .expect("run")
        .status
}

/// From now on, the database of the tenant refuses each update of `table` for
/// which `condition` is true. Returns the statement that ends it.
async fn refuse_updates(state: &AppState, tenant: &str, table: &str, condition: &str) -> String {
    sql(
        state,
        format!(
            "CREATE FUNCTION \"{tenant}\".refuse_{table}() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$"
        ),
    )
    .await;
    sql(
        state,
        format!(
            "CREATE TRIGGER refuse BEFORE UPDATE ON \"{tenant}\".{table} FOR EACH ROW \
             WHEN ({condition}) EXECUTE FUNCTION \"{tenant}\".refuse_{table}()"
        ),
    )
    .await;
    format!("DROP TRIGGER refuse ON \"{tenant}\".{table}")
}

const NO_CANCEL: (&str, &str) = ("workflow_executions", "NEW.status = 'Cancelled'");
const NO_REFUSAL: (&str, &str) = ("workflow_packages", "NEW.build_status = 'failed'");

/// CLOACINA-T-1745: the database refuses the cancel after a revoke for two
/// passes. The package is out of service, the runs are open, and the audit row
/// does not say that the server cancelled them. The pass after that cancels them, the
/// run with no pin too, and a second audit row says so.
#[tokio::test]
#[serial]
async fn a_cancel_that_fails_after_a_revoke_is_tried_again() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1745", "cancel").await;
    let keypair = generate_signing_keypair();
    let key_id = trust(&state, &tenant, &token, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;
    let package_name = package_name_of(&tenant, package_id).await;
    let (reconciler, runtime) = replica(&state, &tenant, None);
    reconciler.reconcile().await.expect("reconcile");
    let runs = [
        running_execution(&tenant, &package_name).await,
        unpinned_execution(&tenant).await,
    ];

    revoke(&state, &tenant, &token, &key_id).await;
    let end = refuse_updates(&state, &tenant, NO_CANCEL.0, NO_CANCEL.1).await;
    for _ in 0..2 {
        reconciler.reconcile().await.expect("reconcile");
        assert!(runtime.get_workflow(T1119_WORKFLOW).is_none());
        assert_eq!(build_state(&tenant, package_id).await.0, "failed");
        assert_eq!(run_status(&tenant, runs[0]).await, "Running");
        assert_eq!(run_status(&tenant, runs[1]).await, "Pending");
        let rows = signer_revoked_rows(&state, &tenant).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0]["detail"]["cancelled_runs"].is_null(), "{rows:?}");
    }

    sql(&state, end).await;
    // The second pass changes nothing more.
    for _ in 0..2 {
        reconciler.reconcile().await.expect("reconcile");
        for run in runs {
            assert_eq!(run_status(&tenant, run).await, "Cancelled");
        }
        assert_eq!(signer_revoked_rows(&state, &tenant).await.len(), 1);
        let rows = audit_rows(&state, &tenant, "package.revoked_runs_cancelled").await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["target"], package_id.to_string());
        assert_eq!(rows[0]["detail"]["cancelled_runs"], 2);
        assert_eq!(
            rows[0]["detail"]["fingerprint"],
            keypair.fingerprint.as_str()
        );
    }

    clean_up(&state, &[&tenant]).await;
}

/// CLOACINA-T-1745: the record of the refusal fails one time, alone or with
/// the cancel. The next pass writes the record and leaves no run open.
#[tokio::test]
#[serial]
async fn a_refusal_that_is_not_recorded_after_a_revoke_is_tried_again() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    for cancel_fails_too in [false, true] {
        let tenant = make_state_tenant(&cleanup, &state, "t1745", "refuse").await;
        let keypair = generate_signing_keypair();
        let key_id = trust(&state, &tenant, &token, &keypair).await;
        let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;
        let package_name = package_name_of(&tenant, package_id).await;
        let (reconciler, runtime) = replica(&state, &tenant, None);
        reconciler.reconcile().await.expect("reconcile");
        let run = running_execution(&tenant, &package_name).await;

        revoke(&state, &tenant, &token, &key_id).await;
        let mut ends = vec![refuse_updates(&state, &tenant, NO_REFUSAL.0, NO_REFUSAL.1).await];
        if cancel_fails_too {
            ends.push(refuse_updates(&state, &tenant, NO_CANCEL.0, NO_CANCEL.1).await);
        }
        reconciler.reconcile().await.expect("reconcile");
        assert!(runtime.get_workflow(T1119_WORKFLOW).is_none());
        assert_eq!(build_state(&tenant, package_id).await.0, "success");
        assert!(signer_revoked_rows(&state, &tenant).await.is_empty());
        assert_eq!(
            run_status(&tenant, run).await == "Cancelled",
            !cancel_fails_too
        );

        for end in ends {
            sql(&state, end).await;
        }
        reconciler.reconcile().await.expect("reconcile");
        assert_eq!(build_state(&tenant, package_id).await.0, "failed");
        assert_eq!(run_status(&tenant, run).await, "Cancelled");
        let rows = signer_revoked_rows(&state, &tenant).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            rows[0]["detail"]["cancelled_runs"],
            i32::from(cancel_fails_too)
        );
        clean_up(&state, &[&tenant]).await;
    }
}

/// CLOACINA-T-1745: the server stops after the revoke of a key, before the
/// cancel. The first pass of the next process, which has loaded nothing,
/// refuses the package and cancels its runs. The same holds for a revoke of the
/// trust ACL of the key.
#[tokio::test]
#[serial]
async fn a_server_that_stops_after_a_revoke_cancels_the_runs_at_its_start() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    for through_acl in [false, true] {
        let tenant = make_state_tenant(&cleanup, &state, "t1745", "restart").await;
        let keypair = generate_signing_keypair();
        let (child_org, key_id) = if through_acl {
            let (org, _) = trust_through_acl(&state, &tenant, &keypair).await;
            (Some(org), String::new())
        } else {
            (None, trust(&state, &tenant, &token, &keypair).await)
        };
        let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;
        let package_name = package_name_of(&tenant, package_id).await;
        let (before, _runtime) = replica(&state, &tenant, None);
        before.reconcile().await.expect("reconcile");
        let runs = [
            running_execution(&tenant, &package_name).await,
            unpinned_execution(&tenant).await,
        ];
        match child_org {
            Some(org) => DbKeyManager::new(DAL::new(state.database.clone()))
                .revoke_trust(tenant_org_id(&tenant), org)
                .await
                .expect("revoke the trust ACL"),
            None => revoke(&state, &tenant, &token, &key_id).await,
        }
        drop(before);

        let (after, runtime) = replica(&state, &tenant, None);
        let result = after.reconcile().await.expect("reconcile");
        assert!(result.packages_loaded.is_empty(), "{result:?}");
        assert!(runtime.get_workflow(T1119_WORKFLOW).is_none());
        let (status, error) = build_state(&tenant, package_id).await;
        assert_eq!(status, "failed");
        assert!(error.unwrap_or_default().contains(&keypair.fingerprint));
        for run in runs {
            assert_eq!(run_status(&tenant, run).await, "Cancelled");
        }
        let rows = signer_revoked_rows(&state, &tenant).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["detail"]["cancelled_runs"], 2);
        clean_up(&state, &[&tenant]).await;
    }
}

/// CLOACINA-T-1745: a package waits for the trust in its key. No revoke took
/// the trust, so a start of the server refuses nothing for good. The package
/// loads after a person trusts the key.
#[tokio::test]
#[serial]
async fn a_key_that_nobody_trusted_yet_refuses_nothing_for_good() {
    let state = state_with(false, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1745", "untrusted").await;
    let keypair = generate_signing_keypair();
    trust(&state, &tenant, &token, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;
    let run = running_execution(&tenant, &package_name_of(&tenant, package_id).await).await;
    // As if no person had trusted the key.
    let fingerprint = &keypair.fingerprint;
    sql(
        &state,
        format!("DELETE FROM trusted_keys WHERE key_fingerprint = '{fingerprint}'"),
    )
    .await;

    let (reconciler, _runtime) = replica(&state, &tenant, None);
    let result = reconciler.reconcile().await.expect("reconcile");
    let failure = load_check_failure(&result).expect("the load check refused the package");
    assert!(failure.contains("untrusted_signer"), "{failure}");
    assert_eq!(build_state(&tenant, package_id).await.0, "success");
    assert_eq!(run_status(&tenant, run).await, "Running");

    trust(&state, &tenant, &token, &keypair).await;
    let (reconciler, _runtime) = replica(&state, &tenant, None);
    let result = reconciler.reconcile().await.expect("reconcile");
    assert_eq!(result.packages_loaded, vec![package_id], "{result:?}");

    clean_up(&state, &[&tenant]).await;
}

/// How many `workflow_cancelled` events the run has.
async fn cancel_events(tenant: &str, run: cloacina::UniversalUuid) -> usize {
    DAL::new(tenant_database(tenant))
        .execution_event()
        .list_by_workflow(run)
        .await
        .expect("events")
        .iter()
        .filter(|event| event.event_type == "workflow_cancelled")
        .count()
}

/// CLOACINA-T-1748: a task of the package runs on an agent at the revoke. The
/// task ends, the server stops its wait, and the server tells the agent to stop
/// the work, as at a cancel by a person. A later pass changes nothing more.
#[tokio::test]
#[serial]
async fn a_revoke_stops_a_task_that_runs_on_an_agent() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1748", "agent").await;
    let keypair = generate_signing_keypair();
    let key_id = trust(&state, &tenant, &token, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;
    let package_name = package_name_of(&tenant, package_id).await;
    let (reconciler, _runtime) = replica(&state, &tenant, None);
    reconciler.reconcile().await.expect("reconcile");
    let dal = DAL::new(tenant_database(&tenant));
    let run = running_execution(&tenant, &package_name).await;
    let placed = task_on_agent(&state, &dal, &tenant, run).await;

    revoke(&state, &tenant, &token, &key_id).await;
    for _ in 0..2 {
        reconciler.reconcile().await.expect("reconcile");
        assert_eq!(run_status(&tenant, run).await, "Cancelled");
        let task = dal.task_execution().get_by_id(placed.task).await.unwrap();
        assert_eq!(task.status, "Cancelled");
        assert_eq!(task.claimed_by, None);
        let packets = cancel_packets(&state, &placed.recipient).await;
        assert_eq!(packets.len(), 1, "one message to the agent");
        assert_eq!(packets[0].dispatch_id, placed.dispatch_id);
        assert_eq!(cancel_events(&tenant, run).await, 1);
    }
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), placed.wait)
            .await
            .expect("the wait ended")
            .is_err(),
        "the wait ends with no report"
    );

    clean_up(&state, &[&tenant]).await;
}

/// CLOACINA-T-1748: at a start, a pass can see the revoke before the server
/// has its fleet executor. The cancel waits for the executor: without it, no
/// agent would hear of the cancel.
#[tokio::test]
#[serial]
async fn the_cancel_after_a_revoke_waits_for_the_fleet_executor() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1748", "start").await;
    let keypair = generate_signing_keypair();
    let key_id = trust(&state, &tenant, &token, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;
    let package_name = package_name_of(&tenant, package_id).await;
    let dal = DAL::new(tenant_database(&tenant));
    let run = running_execution(&tenant, &package_name).await;
    let placed = task_on_agent(&state, &dal, &tenant, run).await;
    revoke(&state, &tenant, &token, &key_id).await;

    let dispatcher = fleet_dispatcher(&tenant);
    let (reconciler, _runtime) = replica_on(&state, &tenant, None, true, None, dispatcher.clone());
    reconciler.reconcile().await.expect("reconcile");
    assert_eq!(build_state(&tenant, package_id).await.0, "failed");
    assert_eq!(run_status(&tenant, run).await, "Running");

    register_fleet(&state, &tenant, &dispatcher);
    reconciler.reconcile().await.expect("reconcile");
    assert_eq!(run_status(&tenant, run).await, "Cancelled");
    assert_eq!(cancel_packets(&state, &placed.recipient).await.len(), 1);

    clean_up(&state, &[&tenant]).await;
}

/// CLOACINA-T-1745: two replicas see the revoke at the same time. There is one
/// refusal on record, and the audit rows together count each run one time.
#[tokio::test]
#[serial]
async fn two_replicas_that_see_a_revoke_at_the_same_time_cancel_each_run_once() {
    const RUNS: u64 = 40;
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1745", "both").await;
    let keypair = generate_signing_keypair();
    let key_id = trust(&state, &tenant, &token, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;
    let package_name = package_name_of(&tenant, package_id).await;
    let (first, _first_runtime) = replica(&state, &tenant, None);
    let (second, _second_runtime) = replica(&state, &tenant, None);
    first.reconcile().await.expect("reconcile");
    second.reconcile().await.expect("reconcile");
    let mut runs = Vec::new();
    for _ in 0..RUNS {
        runs.push(running_execution(&tenant, &package_name).await);
    }

    let dal = DAL::new(tenant_database(&tenant));
    let placed = task_on_agent(&state, &dal, &tenant, runs[0]).await;

    revoke(&state, &tenant, &token, &key_id).await;
    let (a, b) = tokio::join!(first.reconcile(), second.reconcile());
    a.expect("reconcile");
    b.expect("reconcile");

    for run in runs {
        assert_eq!(run_status(&tenant, run).await, "Cancelled");
        assert_eq!(cancel_events(&tenant, run).await, 1);
    }
    assert_eq!(cancel_packets(&state, &placed.recipient).await.len(), 1);
    let mut rows = signer_revoked_rows(&state, &tenant).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.extend(audit_rows(&state, &tenant, "package.revoked_runs_cancelled").await);
    let cancelled: u64 = rows
        .iter()
        .map(|r| r["detail"]["cancelled_runs"].as_u64().expect("a number"))
        .sum();
    assert_eq!(cancelled, RUNS, "{rows:?}");

    clean_up(&state, &[&tenant]).await;
}

/// The Python fixture packed again as version 99.0.0 of its package.
fn later_version_bytes() -> Vec<u8> {
    repack(&package_bytes(), |source| set_version(source, "99.0.0"))
}

/// Writes `version` into the `package.toml` of a package folder.
fn set_version(source: &std::path::Path, version: &str) {
    let manifest_path = source.join("package.toml");
    let manifest: String = std::fs::read_to_string(&manifest_path)
        .expect("read package.toml")
        .lines()
        .map(|line| {
            if line.starts_with("version = ") {
                format!("version = \"{version}\"\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    std::fs::write(&manifest_path, manifest).expect("write package.toml");
}

/// CLOACINA-T-1745: a later version, which a live key signed, replaced the
/// version of the revoked key. The server keeps no earlier version loaded. The
/// check still cancels the run on the earlier version. The later version and
/// its runs go on, also through a cancel that fails and runs again.
#[tokio::test]
#[serial]
async fn a_revoke_cancels_the_runs_of_a_replaced_version_and_no_run_of_the_later_one() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1745", "later").await;
    let old_key = generate_signing_keypair();
    let new_key = generate_signing_keypair();
    let old_id = trust(&state, &tenant, &token, &old_key).await;
    trust(&state, &tenant, &token, &new_key).await;
    let replaced = upload_signed_described(&state, &tenant, &token, &old_key).await;
    let package_name = package_name_of(&tenant, replaced).await;
    let (reconciler, runtime) = replica(&state, &tenant, None);
    reconciler.reconcile().await.expect("reconcile");
    let old_run = running_execution(&tenant, &package_name).await;
    let dal = DAL::new(tenant_database(&tenant));
    let on_old = task_on_agent(&state, &dal, &tenant, old_run).await;

    let bytes = later_version_bytes();
    let answer = upload(&state, &tenant, &token, &sign(&bytes, &new_key)).await;
    assert_eq!(answer.0, StatusCode::CREATED, "body: {:?}", answer.1);
    let later =
        uuid::Uuid::parse_str(answer.1["package_id"].as_str().expect("package id")).expect("uuid");
    let _ = state.tenant_runners.shutdown_all().await;
    mark_built_described(&state, &tenant, later).await;
    let result = reconciler.reconcile().await.expect("reconcile");
    assert_eq!(result.packages_loaded, vec![later], "{result:?}");
    let new_runs = [
        running_execution(&tenant, &package_name).await,
        unpinned_execution(&tenant).await,
    ];
    let on_new = task_on_agent(&state, &dal, &tenant, new_runs[0]).await;

    revoke(&state, &tenant, &token, &old_id).await;
    let end = refuse_updates(&state, &tenant, NO_CANCEL.0, NO_CANCEL.1).await;
    reconciler.reconcile().await.expect("reconcile");
    assert_eq!(run_status(&tenant, old_run).await, "Running");
    sql(&state, end).await;
    reconciler.reconcile().await.expect("reconcile");

    assert_eq!(run_status(&tenant, old_run).await, "Cancelled");
    assert_eq!(cancel_packets(&state, &on_old.recipient).await.len(), 1);
    assert!(cancel_packets(&state, &on_new.recipient).await.is_empty());
    let database = tenant_database(&tenant);
    let versions = DAL::new(database.clone())
        .workflow_registry(cloacina::dal::PackageBlobStore::new(database))
        .list_package_versions(&package_name)
        .await
        .expect("versions");
    let old = versions.iter().find(|v| v.id == replaced);
    assert_eq!(old.expect("the replaced version").build_status, "failed");
    assert_eq!(run_status(&tenant, new_runs[0]).await, "Running");
    assert_eq!(run_status(&tenant, new_runs[1]).await, "Pending");
    assert_eq!(build_state(&tenant, later).await.0, "success");
    assert!(runtime.get_workflow(T1119_WORKFLOW).is_some());

    clean_up(&state, &[&tenant]).await;
}

/// A key of the verification org of the server signs a package in two
/// tenants. A revoke through the library, with no route and no notice, refuses
/// the package in both tenants at their next pass.
#[tokio::test]
#[serial]
async fn a_revoke_of_a_server_org_key_reaches_each_tenant_it_signed_for() {
    let server_org = cloacina::UniversalUuid::new_v4();
    let state = state_with(true, Some(server_org)).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let first = make_state_tenant(&cleanup, &state, "t1062", "srv_a").await;
    let second = make_state_tenant(&cleanup, &state, "t1062", "srv_b").await;
    let keypair = generate_signing_keypair();
    let km = DbKeyManager::new(DAL::new(state.database.clone()));
    let server_key = km
        .trust_public_key(server_org, &keypair.public_key, Some(KEY_NAME))
        .await
        .expect("trust the key in the server org");

    let mut replicas = Vec::new();
    for tenant in [&first, &second] {
        let package_id = upload_signed_described(&state, tenant, &token, &keypair).await;
        let (reconciler, runtime) = replica(&state, tenant, Some(server_org));
        let result = reconciler.reconcile().await.expect("reconcile");
        assert_eq!(result.packages_loaded, vec![package_id], "{result:?}");
        replicas.push((tenant, package_id, reconciler, runtime));
    }

    km.revoke_trusted_key(server_org, server_key.id)
        .await
        .expect("revoke in the server org");
    for (tenant, package_id, reconciler, runtime) in &replicas {
        reconciler
            .reconcile()
            .await
            .expect("reconcile after the revoke");
        assert!(runtime.get_workflow(T1119_WORKFLOW).is_none());
        let (status, error) = build_state(tenant, *package_id).await;
        assert_eq!(status, "failed");
        assert!(error.unwrap_or_default().contains(&keypair.fingerprint));
        assert_eq!(signer_revoked_rows(&state, tenant).await.len(), 1);
    }

    clean_up(&state, &[&first, &second]).await;
}

/// A revoke ends a version. The same files with the signature of a live key
/// bring the version back: it waits for a build, and then it loads.
#[tokio::test]
#[serial]
async fn a_new_signature_brings_a_refused_version_back() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1780", "second").await;
    let old_key = generate_signing_keypair();
    let new_key = generate_signing_keypair();
    let old_id = trust(&state, &tenant, &token, &old_key).await;
    trust(&state, &tenant, &token, &new_key).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &old_key).await;

    let (reconciler, runtime) = replica(&state, &tenant, None);
    let result = reconciler.reconcile().await.expect("reconcile");
    assert_eq!(result.packages_loaded, vec![package_id], "{result:?}");

    revoke(&state, &tenant, &token, &old_id).await;
    let result = reconciler
        .reconcile()
        .await
        .expect("reconcile after the revoke");
    assert!(result.packages_loaded.is_empty(), "{result:?}");
    assert!(runtime.get_workflow(T1119_WORKFLOW).is_none());
    assert_eq!(build_state(&tenant, package_id).await.0, "failed");

    let again = upload_signed_described(&state, &tenant, &token, &new_key).await;
    assert_eq!(again, package_id);
    let signed = sign(&package_bytes(), &new_key);
    assert_eq!(stored_signatures(&tenant).await, [signature_of(&signed)]);
    let result = reconciler.reconcile().await.expect("reconcile");
    assert_eq!(result.packages_loaded, vec![package_id], "{result:?}");
    assert!(runtime.get_workflow(T1119_WORKFLOW).is_some());

    clean_up(&state, &[&tenant]).await;
}

// ----- keys trusted through a trust ACL (CLOACINA-T-1151) -----

/// The `org_id` of the tenant trusts a child `org_id` through a trust ACL,
/// and the child trusts `keypair`. Returns the child `org_id` and the id of
/// the key.
async fn trust_through_acl(
    state: &AppState,
    tenant: &str,
    keypair: &GeneratedKeypair,
) -> (cloacina::UniversalUuid, cloacina::UniversalUuid) {
    let child_org = cloacina::UniversalUuid::new_v4();
    let km = DbKeyManager::new(DAL::new(state.database.clone()));
    km.grant_trust(tenant_org_id(tenant), child_org)
        .await
        .expect("grant the trust ACL");
    let key = km
        .trust_public_key(child_org, &keypair.public_key, Some(KEY_NAME))
        .await
        .expect("trust the key in the child org");
    (child_org, key.id)
}

/// A key of a child `org_id`, which the tenant trusts through a trust ACL,
/// signs a package. Two replicas load the package. The child revokes the key.
/// At the next pass of each replica, no runtime has the package. The row is
/// `failed` with the fingerprint of the key, and one audit row records the
/// refusal.
#[tokio::test]
#[serial]
async fn a_revoke_of_a_key_trusted_through_a_trust_acl_unloads_its_package() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "acl_key").await;
    let keypair = generate_signing_keypair();
    let (child_org, key_id) = trust_through_acl(&state, &tenant, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;

    let (first, first_runtime) = replica(&state, &tenant, None);
    let (second, second_runtime) = replica(&state, &tenant, None);
    for (reconciler, runtime) in [(&first, &first_runtime), (&second, &second_runtime)] {
        let result = reconciler.reconcile().await.expect("reconcile");
        assert_eq!(result.packages_loaded, vec![package_id], "{result:?}");
        assert!(runtime.get_workflow(T1119_WORKFLOW).is_some());
    }

    DbKeyManager::new(DAL::new(state.database.clone()))
        .revoke_trusted_key(child_org, key_id)
        .await
        .expect("revoke the key in the child org");
    for (reconciler, runtime) in [(&first, &first_runtime), (&second, &second_runtime)] {
        let result = reconciler
            .reconcile()
            .await
            .expect("reconcile after the revoke");
        assert!(
            runtime.get_workflow(T1119_WORKFLOW).is_none(),
            "a replica can still start a run of the package: {result:?}"
        );
    }
    let (status, error) = build_state(&tenant, package_id).await;
    assert_eq!(status, "failed");
    assert!(
        error.unwrap_or_default().contains(&keypair.fingerprint),
        "the error names the key"
    );
    assert_eq!(signer_revoked_rows(&state, &tenant).await.len(), 1);

    clean_up(&state, &[&tenant]).await;
}

/// The `org_id` of the tenant revokes the trust ACL through which it trusts
/// the key that signed a loaded package. At the next pass, the replica unloads
/// the package and cancels its run that did not end.
#[tokio::test]
#[serial]
async fn a_revoke_of_the_trust_acl_unloads_the_package_and_cancels_its_runs() {
    let state = state_with(true, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "acl").await;
    let keypair = generate_signing_keypair();
    let (child_org, _) = trust_through_acl(&state, &tenant, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;
    let package_name = package_name_of(&tenant, package_id).await;

    let (reconciler, runtime) = replica(&state, &tenant, None);
    let result = reconciler.reconcile().await.expect("reconcile");
    assert_eq!(result.packages_loaded, vec![package_id], "{result:?}");
    let run = running_execution(&tenant, &package_name).await;

    DbKeyManager::new(DAL::new(state.database.clone()))
        .revoke_trust(tenant_org_id(&tenant), child_org)
        .await
        .expect("revoke the trust ACL");
    let result = reconciler
        .reconcile()
        .await
        .expect("reconcile after the revoke");
    assert!(
        runtime.get_workflow(T1119_WORKFLOW).is_none(),
        "the package is still loaded: {result:?}"
    );
    assert_eq!(build_state(&tenant, package_id).await.0, "failed");
    let execution = DAL::new(tenant_database(&tenant))
        .workflow_execution()
        .get_by_id(run)
        .await
        .expect("run");
    assert_eq!(execution.status, "Cancelled");
    let rows = signer_revoked_rows(&state, &tenant).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["detail"]["cancelled_runs"], 1);

    clean_up(&state, &[&tenant]).await;
}

/// With signatures not required, a revoke changes no loaded package.
#[tokio::test]
#[serial]
async fn with_signatures_not_required_a_revoke_changes_nothing() {
    let state = state_with(false, None).await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "off").await;
    let keypair = generate_signing_keypair();
    let key_id = trust(&state, &tenant, &token, &keypair).await;
    let package_id = upload_signed_described(&state, &tenant, &token, &keypair).await;

    let (reconciler, runtime) = replica_with(&state, &tenant, None, false, None);
    let result = reconciler.reconcile().await.expect("reconcile");
    assert_eq!(result.packages_loaded, vec![package_id], "{result:?}");

    revoke(&state, &tenant, &token, &key_id).await;
    let result = reconciler
        .reconcile()
        .await
        .expect("reconcile after the revoke");
    assert!(result.packages_unloaded.is_empty(), "{result:?}");
    assert!(runtime.get_workflow(T1119_WORKFLOW).is_some());
    assert_eq!(build_state(&tenant, package_id).await.0, "success");
    assert!(signer_revoked_rows(&state, &tenant).await.is_empty());

    clean_up(&state, &[&tenant]).await;
}

/// A package that goes into the tables of a tenant without the upload route
/// fails at load when the tenant requires signatures. This is true with no
/// signature, and with the signature of a key that the tenant does not trust.
#[tokio::test]
#[serial]
async fn an_unsigned_package_put_into_a_tenant_is_refused_at_load() {
    let state = state_with(true, None).await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1062", "unsigned").await;
    let bytes = package_bytes();

    // The package goes straight into the tenant's registry.
    let database = tenant_database(&tenant);
    let mut registry = DAL::new(database.clone())
        .workflow_registry(cloacina::dal::PackageBlobStore::new(database.clone()));
    let package_id = registry
        .register_workflow_package(bytes.clone())
        .await
        .expect("register");
    mark_built(&state, &tenant, package_id).await;

    // No signature.
    let result = tenant_reconciler(&state, &tenant, None)
        .reconcile()
        .await
        .expect("reconcile");
    assert!(result.packages_loaded.is_empty(), "{result:?}");
    let failure = load_check_failure(&result).expect("refused with no signature");
    assert!(failure.contains("missing_signature"), "{failure}");

    // The signature of a key that only the writer trusts.
    let keypair = generate_signing_keypair();
    let org = cloacina::UniversalUuid::new_v4();
    DbKeyManager::new(DAL::new(database.clone()))
        .trust_public_key(org, &keypair.public_key, None)
        .await
        .expect("trust");
    let mut registry = registry.author_trust(AuthorTrust::of_database(vec![org], database, true));
    let again = registry
        .register_workflow_package(sign(&bytes, &keypair))
        .await
        .expect("register");
    assert_eq!(again, package_id);
    let result = tenant_reconciler(&state, &tenant, None)
        .reconcile()
        .await
        .expect("reconcile");
    assert!(result.packages_loaded.is_empty(), "{result:?}");
    let failure = load_check_failure(&result).expect("refused with an untrusted signer");
    assert!(failure.contains("untrusted_signer"), "{failure}");

    clean_up(&state, &[&tenant]).await;
}
