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

//! Router tests of the audit record (CLOACINA-T-1024). They need Postgres,
//! like the other router tests of this crate.

use super::*;
use cloacina_service_dal::ServiceDal;

/// Makes a key in the `public` tenant with a name that no other test run has.
/// Then a test can read back only its own audit rows with `actor=<name>`.
async fn audit_test_key(state: &AppState, role: &str, platform_admin: bool) -> (String, String) {
    let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
    let name = format!("audit-test-{}", uuid::Uuid::new_v4().simple());
    let tenant = if platform_admin { None } else { Some("public") };
    cloacina::dal::DAL::new(state.database.clone())
        .api_keys()
        .create_key(&hash, &name, tenant, platform_admin, role)
        .await
        .expect("create audit test key");
    (plaintext, name)
}

fn authed(method: &str, uri: &str, token: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

/// The audit rows of the `public` tenant that the key named `actor` wrote,
/// newest first.
async fn audit_rows_of(state: &AppState, token: &str, actor: &str) -> Vec<serde_json::Value> {
    let (status, body) = send_request(
        build_router(state.clone()),
        authed(
            "GET",
            &format!("/v1/tenants/public/audit?actor={actor}&limit=200"),
            token,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    body["items"].as_array().cloned().unwrap_or_default()
}

/// The Python fixture, packed again under a package name that no other test
/// run has. Returns the archive bytes and the name (CLOACINA-T-1094).
///
/// All test runs share the test database, and it keeps its rows. An upload of
/// bytes that a live row already has returns the id of that row. The delete
/// route does not remove a package that no build made. Thus the unchanged
/// fixture gets the package id of an earlier run, and not all audit rows of
/// that id are from this run. New bytes get a new package id.
fn python_fixture_of_this_run() -> (Vec<u8>, String) {
    use cloacina::cloacina_workflow_plugin::{fidius_core, unpack_limit};

    let name = format!("audit-fixture-{}", uuid::Uuid::new_v4().simple());
    let work = tempfile::tempdir().expect("temp dir");
    let source =
        unpack_limit::unpack_package(&fixture_path("python-workflow.cloacina"), work.path())
            .expect("unpack the fixture");
    let manifest_path = source.join("package.toml");
    let manifest = std::fs::read_to_string(&manifest_path).expect("read package.toml");
    let old_name = "name = \"test-fixture-python\"";
    assert!(manifest.contains(old_name), "manifest: {manifest}");
    std::fs::write(
        &manifest_path,
        manifest.replace(old_name, &format!("name = \"{name}\"")),
    )
    .expect("write package.toml");
    let archive = work.path().join("of-this-run.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).expect("pack the fixture");
    (std::fs::read(&archive).expect("read the archive"), name)
}

/// Removes the package row of this run and its stored archive. No build made
/// the package, so the delete route leaves it. Without this step, each run
/// leaves one more pending package in the shared database.
async fn remove_package_row(state: &AppState, package_id: &str) {
    use diesel::RunQueryDsl;

    // Parsed, so the text put in the statement is a UUID and nothing else.
    let id = uuid::Uuid::parse_str(package_id).expect("package id is a UUID");
    let conn = state
        .database
        .get_postgres_connection()
        .await
        .expect("connection");
    conn.interact(move |conn| {
        diesel::sql_query(format!(
            "WITH gone AS (DELETE FROM workflow_packages WHERE id = '{id}' RETURNING registry_id) \
             DELETE FROM workflow_registry WHERE id IN (SELECT registry_id FROM gone)"
        ))
        .execute(conn)
    })
    .await
    .expect("interact")
    .expect("remove the package row");
}

async fn upload_package(state: &AppState, token: &str, package_data: &[u8]) -> String {
    let (boundary, body_bytes) = multipart_file_body(package_data);
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body_bytes))
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::CREATED, "body: {body:?}");
    body["package_id"].as_str().expect("package_id").to_string()
}

#[tokio::test]
#[serial]
async fn test_audit_upload_writes_a_row_and_names_the_uploader() {
    let state = test_state().await;
    let (token, key_name) = audit_test_key(&state, "admin", true).await;

    // A package of this run: its id is new, so every audit row of the id is
    // a row of this run (CLOACINA-T-1094).
    let (package_data, package_name) = python_fixture_of_this_run();
    let package_id = upload_package(&state, &token, &package_data).await;

    let rows = audit_rows_of(&state, &token, &key_name).await;
    let uploads: Vec<_> = rows
        .iter()
        .filter(|r| r["action"] == "package.upload")
        .collect();
    assert_eq!(uploads.len(), 1, "one upload, one row: {rows:?}");
    let upload = uploads[0];
    assert_eq!(upload["tenant_id"], "public");
    assert_eq!(upload["target_kind"], "package");
    assert_eq!(upload["target"], package_id.as_str());
    assert_eq!(upload["outcome"], "ok");
    assert_eq!(upload["actor_key_name"], key_name.as_str());
    assert!(upload["actor_identity"].is_null(), "a manual key has none");
    assert_eq!(upload["detail"]["package_name"], package_name.as_str());
    assert_eq!(upload["detail"]["version"], "1.0.0");
    assert_eq!(
        upload["detail"]["content_hash"].as_str().map(str::len),
        Some(64)
    );
    // The package bytes are not in the row.
    assert!(upload["detail"].get("file").is_none());

    // The package detail names the uploader, read from the audit record: the
    // actor of the first `package.upload` row of the package id.
    let (status, detail) = send_request(
        build_router(state.clone()),
        authed(
            "GET",
            &format!("/v1/tenants/public/workflows/{package_id}"),
            &token,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {detail:?}");
    assert_eq!(detail["uploaded_by"], key_name.as_str());

    // The delete is recorded too, by name and version.
    delete_workflow_if_exists(&state, &token, &package_name, "1.0.0").await;
    let rows = audit_rows_of(&state, &token, &key_name).await;
    let delete = rows
        .iter()
        .find(|r| r["action"] == "package.delete")
        .expect("a package.delete row");
    assert_eq!(delete["target"], package_name.as_str());
    assert_eq!(delete["detail"]["version"], "1.0.0");

    remove_package_row(&state, &package_id).await;
}

/// Pause and resume of a schedule. The target is a trigger schedule that the
/// test makes through the DAL. A workflow pause needs a built package, and the
/// router tests have no compiler.
#[tokio::test]
#[serial]
async fn test_audit_trigger_pause_and_resume_write_rows() {
    let state = test_state().await;
    let (token, key_name) = audit_test_key(&state, "admin", true).await;

    let trigger = format!("audit-trigger-{}", uuid::Uuid::new_v4().simple());
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let schedule = dal
        .schedule()
        .create(cloacina::models::schedule::NewSchedule::trigger(
            &trigger,
            "audit_no_such_workflow",
            std::time::Duration::from_secs(3600),
        ))
        .await
        .expect("create trigger schedule");

    for (verb, action) in [("pause", "trigger.pause"), ("resume", "trigger.resume")] {
        let (status, body) = send_request(
            build_router(state.clone()),
            authed(
                "POST",
                &format!("/v1/tenants/public/triggers/{trigger}/{verb}"),
                &token,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{verb} body: {body:?}");

        let rows = audit_rows_of(&state, &token, &key_name).await;
        // Newest first: the row of this call is the first one.
        assert_eq!(rows[0]["action"], action);
        assert_eq!(rows[0]["target_kind"], "trigger");
        assert_eq!(rows[0]["target"], trigger.as_str());
        assert_eq!(rows[0]["outcome"], "ok");
        assert_eq!(
            rows[0]["detail"]["schedule_id"],
            schedule.id.0.to_string().as_str()
        );
    }
    dal.schedule()
        .delete(schedule.id)
        .await
        .expect("delete trigger schedule");

    // A pause of a trigger that is not there fails and writes no row.
    let before = audit_rows_of(&state, &token, &key_name).await.len();
    let (status, _) = send_request(
        build_router(state.clone()),
        authed(
            "POST",
            "/v1/tenants/public/triggers/audit_no_such_trigger/pause",
            &token,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(audit_rows_of(&state, &token, &key_name).await.len(), before);
}

/// A manual run. The router tests have no loaded workflow, so this test does
/// not cover a run that starts. It covers the two other outcomes. A run that
/// fails writes no row. A run that the authorization refuses writes a
/// `denied` row.
#[tokio::test]
#[serial]
async fn test_audit_manual_run_failed_writes_none_and_denied_writes_denied() {
    let state = test_state().await;
    let (admin_token, admin_name) = audit_test_key(&state, "admin", true).await;
    let (read_token, read_name) = audit_test_key(&state, "read", false).await;

    let run = |token: &str| {
        axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows/audit_no_such_workflow/execute")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from("{}"))
            .unwrap()
    };

    // The admin key may run it; the workflow is not there, so the run fails.
    let (status, _) = send_request(build_router(state.clone()), run(&admin_token)).await;
    assert!(!status.is_success(), "status: {status}");
    let rows = audit_rows_of(&state, &admin_token, &admin_name).await;
    assert!(
        rows.iter().all(|r| r["action"] != "workflow.run"),
        "a failed run writes no row: {rows:?}"
    );

    // A read key may not run it: 403 and a `denied` row.
    let (status, _) = send_request(build_router(state.clone()), run(&read_token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let rows = audit_rows_of(&state, &admin_token, &read_name).await;
    assert_eq!(rows.len(), 1, "rows: {rows:?}");
    assert_eq!(rows[0]["action"], "workflow.run");
    assert_eq!(rows[0]["outcome"], "denied");
    assert_eq!(rows[0]["tenant_id"], "public");
    assert!(rows[0]["target"].is_null());
    assert_eq!(rows[0]["detail"]["reason"], "insufficient_role");
    assert_eq!(
        rows[0]["detail"]["path"],
        "/v1/tenants/public/workflows/{name}/execute"
    );

    // A denied read writes no row.
    let (status, _) = send_request(
        build_router(state.clone()),
        authed("GET", "/v1/tenants", &read_token),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        audit_rows_of(&state, &admin_token, &read_name).await.len(),
        1
    );
}

#[tokio::test]
#[serial]
async fn test_audit_list_is_admin_only_and_pages() {
    let state = test_state().await;
    let (admin_token, admin_name) = audit_test_key(&state, "admin", true).await;
    let (tenant_admin_token, _) = audit_test_key(&state, "admin", false).await;
    let (write_token, _) = audit_test_key(&state, "write", false).await;

    // The tenant list: a tenant admin may read it, a write key may not.
    let tenant_list = |token: &str| authed("GET", "/v1/tenants/public/audit?limit=1", token);
    let (status, _) = send_request(
        build_router(state.clone()),
        tenant_list(&tenant_admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send_request(build_router(state.clone()), tenant_list(&write_token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The global list: the platform admin only.
    let global = |token: &str, q: &str| authed("GET", &format!("/v1/audit{q}"), token);
    let (status, _) =
        send_request(build_router(state.clone()), global(&tenant_admin_token, "")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Two rows by this key (two keys made through the API), then one row per
    // page with the cursor.
    for _ in 0..2 {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/keys")
            .header("Authorization", format!("Bearer {admin_token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"name":"audit-page-key","role":"read"}"#))
            .unwrap();
        let (status, body) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status, StatusCode::CREATED, "body: {body:?}");
    }
    let q = format!("?actor={admin_name}&action=key.create&limit=1");
    let (status, page1) = send_request(build_router(state.clone()), global(&admin_token, &q)).await;
    assert_eq!(status, StatusCode::OK, "body: {page1:?}");
    assert_eq!(page1["total"], 1);
    let cursor = page1["next_cursor"]
        .as_i64()
        .expect("a full page has a cursor");
    assert_eq!(page1["items"][0]["id"], cursor);
    // The new key's plaintext is not in the row.
    assert!(page1["items"][0]["detail"].get("key").is_none());

    let q2 = format!("{q}&cursor={cursor}");
    let (_, page2) = send_request(build_router(state.clone()), global(&admin_token, &q2)).await;
    assert_eq!(page2["total"], 1);
    assert!(page2["items"][0]["id"].as_i64().unwrap() < cursor);

    // A bad limit and a bad time are 400.
    for bad in ["?limit=0", "?limit=201", "?since=yesterday"] {
        let (status, _) =
            send_request(build_router(state.clone()), global(&admin_token, bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
}

/// CLOACINA-T-1773: a change of a key, a trusted key, an account or a tenant
/// that the handler refuses writes one `denied` row. The reason is the error
/// code of the response. No text of the caller is in the row.
#[tokio::test]
#[serial]
async fn a_refused_change_of_a_key_an_account_or_a_tenant_writes_one_denied_row() {
    const PASTED: &str = "pasted-text-of-the-caller";
    let state = test_state().await;
    let (token, name) = audit_test_key(&state, "admin", true).await;
    let public_key = hex::encode(cloacina::crypto::generate_signing_keypair().public_key);
    let unknown = uuid::Uuid::new_v4().to_string();
    let send = |method: &str, path: &str, body: serde_json::Value| {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        send_request(build_router(state.clone()), request)
    };

    let trusted = "/v1/tenants/public/trusted-keys";
    let add = serde_json::json!({ "public_key": public_key, "name": PASTED });
    let (status, body) = send("POST", trusted, add.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "body: {body:?}");
    let trusted_id = body["id"].as_str().expect("id").to_string();

    let none = serde_json::json!({});
    // Method, path, body, action, reason, and if the row has the target.
    let refused = [
        (
            "POST",
            trusted.to_string(),
            add,
            "trusted_key.add",
            "trusted_key_exists",
            false,
        ),
        (
            "POST",
            trusted.to_string(),
            serde_json::json!({ "public_key": PASTED }),
            "trusted_key.add",
            "invalid_public_key",
            false,
        ),
        // The body does not reach the handler.
        (
            "POST",
            trusted.to_string(),
            serde_json::json!([PASTED]),
            "trusted_key.add",
            "invalid_request",
            false,
        ),
        (
            "DELETE",
            format!("{trusted}/{unknown}"),
            none.clone(),
            "trusted_key.revoke",
            "trusted_key_not_found",
            true,
        ),
        (
            "DELETE",
            format!("{trusted}/{PASTED}"),
            none.clone(),
            "trusted_key.revoke",
            "invalid_key_id",
            false,
        ),
        (
            "POST",
            "/v1/tenants/public/keys".to_string(),
            serde_json::json!({ "name": PASTED, "role": PASTED }),
            "key.create",
            "invalid_request",
            false,
        ),
        (
            "DELETE",
            format!("/v1/tenants/public/keys/{unknown}"),
            none.clone(),
            "key.revoke",
            "key_not_found",
            true,
        ),
        (
            "DELETE",
            format!("/v1/auth/keys/{PASTED}"),
            none.clone(),
            "key.revoke",
            "invalid_key_id",
            false,
        ),
        (
            "POST",
            "/v1/tenants/public/accounts".to_string(),
            serde_json::json!({ "username": PASTED, "password": PASTED, "role": PASTED }),
            "account.create",
            "invalid_request",
            false,
        ),
        (
            "DELETE",
            format!("/v1/tenants/public/accounts/{unknown}"),
            none.clone(),
            "account.disable",
            "account_not_found",
            true,
        ),
        (
            "DELETE",
            format!("/v1/tenants/{PASTED}%20x"),
            none.clone(),
            "tenant.delete",
            "tenant_removal_failed",
            false,
        ),
    ];
    for (method, path, body, ..) in &refused {
        let (status, body) = send(method, path, body.clone()).await;
        assert!(
            status.is_client_error(),
            "{method} {path}: {status} {body:?}"
        );
    }

    let (status, body) = send_request(
        build_router(state.clone()),
        authed("GET", &format!("/v1/audit?actor={name}&limit=200"), &token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let mut rows = body["items"].as_array().cloned().expect("items");
    rows.reverse();
    // The first row is the add that succeeded. It has the name of the key.
    let added = rows.remove(0);
    assert_eq!(added["outcome"], "ok");
    assert_eq!(rows.len(), refused.len(), "rows: {rows:#?}");
    for (row, (method, path, _, action, reason, has_target)) in rows.iter().zip(&refused) {
        assert_eq!(row["action"], *action, "{method} {path}: {row}");
        assert_eq!(row["outcome"], "denied", "{method} {path}: {row}");
        assert_eq!(
            row["detail"],
            serde_json::json!({ "reason": reason }),
            "{method} {path}"
        );
        if *has_target {
            assert_eq!(row["target"], unknown.as_str(), "{method} {path}");
        } else {
            assert!(row["target"].is_null(), "{method} {path}: {row}");
        }
        let text = row.to_string();
        assert!(!text.contains(PASTED), "{method} {path}: {text}");
        assert!(!text.contains(&public_key), "{method} {path}: {text}");
    }

    let (status, _) = send("DELETE", &format!("{trusted}/{trusted_id}"), none).await;
    assert_eq!(status, StatusCode::OK);
}

/// CLOACINA-T-1789: the row holds no value of a secret and no name that the
/// tenant does not have.
#[tokio::test]
#[serial]
async fn a_refused_change_of_a_secret_a_limit_a_pool_or_a_source_writes_one_denied_row() {
    use base64::Engine as _;
    use cloacina::security::KEK_ENV_VAR;

    const PASTED: &str = "pasted-text-of-the-caller";
    let state = test_state().await;
    let (token, name) = audit_test_key(&state, "admin", true).await;
    let pool = format!("p{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let send = |method: &str, path: &str, body: serde_json::Value| {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        send_request(build_router(state.clone()), request)
    };
    // The key of `secret_factory_resolves_stored_secret_end_to_end`: the data
    // key of the `public` tenant stays wrapped under it.
    // SAFETY: the tests that read the KEK are `#[serial]`.
    unsafe {
        std::env::set_var(
            KEK_ENV_VAR,
            base64::engine::general_purpose::STANDARD.encode([5u8; 32]),
        )
    };

    let base = "/v1/tenants/public";
    let pool_path = format!("{base}/pools/{pool}");
    let (status, body) = send("PUT", &pool_path, serde_json::json!({ "max_agents": 1 })).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");

    let pasted = serde_json::json!([PASTED]);
    let none = serde_json::json!({});
    // Method, path, body, action, reason and target.
    let refused = [
        (
            "POST",
            format!("{base}/secrets"),
            pasted.clone(),
            "secret.create",
            "invalid_request",
            None,
        ),
        (
            "PUT",
            format!("{base}/secrets/{PASTED}"),
            serde_json::json!({ "fields": { "password": PASTED } }),
            "secret.rotate",
            "secret_not_found",
            None,
        ),
        (
            "DELETE",
            format!("{base}/secrets/{PASTED}"),
            none.clone(),
            "secret.delete",
            "secret_not_found",
            None,
        ),
        (
            "POST",
            format!("{base}/limits"),
            pasted.clone(),
            "limit.set",
            "invalid_request",
            Some("public"),
        ),
        (
            "PUT",
            format!("{base}/pools/{PASTED}"),
            pasted.clone(),
            "pool.set",
            "invalid_pool_settings",
            None,
        ),
        (
            "DELETE",
            format!("{base}/pools/{PASTED}"),
            none.clone(),
            "pool.delete",
            "pool_not_found",
            None,
        ),
        // The tenant has this pool, so the row names it.
        (
            "DELETE",
            pool_path.clone(),
            none.clone(),
            "pool.delete",
            "pool_has_agents",
            Some(pool.as_str()),
        ),
        (
            "PUT",
            format!("{base}/package-sources/{PASTED}"),
            pasted,
            "package_source.set",
            "invalid_request",
            None,
        ),
        (
            "DELETE",
            format!("{base}/package-sources/{PASTED}"),
            none.clone(),
            "package_source.delete",
            "package_source_not_found",
            None,
        ),
    ];
    let mut answers = Vec::new();
    for (method, path, body, ..) in &refused {
        answers.push(send(method, path, body.clone()).await);
    }
    // SAFETY: the tests that read the KEK are `#[serial]`.
    unsafe { std::env::remove_var(KEK_ENV_VAR) };
    let (status, body) = send("PUT", &pool_path, serde_json::json!({ "max_agents": 0 })).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let (status, body) = send("DELETE", &pool_path, none).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "body: {body:?}");
    for ((status, body), (method, path, ..)) in answers.iter().zip(&refused) {
        assert!(
            status.is_client_error(),
            "{method} {path}: {status} {body:?}"
        );
    }

    let mut rows = audit_rows_of(&state, &token, &name).await;
    rows.retain(|r| r["outcome"] == "denied");
    rows.reverse();
    assert_eq!(rows.len(), refused.len(), "rows: {rows:#?}");
    for (row, (method, path, _, action, reason, target)) in rows.iter().zip(&refused) {
        assert_eq!(row["action"], *action, "{method} {path}: {row}");
        assert_eq!(
            row["detail"],
            serde_json::json!({ "reason": reason }),
            "{method} {path}"
        );
        assert_eq!(row["target"].as_str(), *target, "{method} {path}");
        assert!(!row.to_string().contains(PASTED), "{method} {path}: {row}");
    }
}

#[derive(Clone, Default)]
struct LogBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// CLOACINA-T-1789: a caller puts text in the path or in the query string.
/// The audit row of the refusal and the server log do not hold it.
#[tokio::test]
#[serial]
async fn a_refusal_records_the_route_and_known_ids_and_not_the_path_of_the_caller() {
    const PASTED: &str = "pasted-text-of-the-caller";
    let state = test_state().await;
    let (admin, _) = audit_test_key(&state, "admin", true).await;
    let (reader, name) = audit_test_key(&state, "read", false).await;
    let id = uuid::Uuid::new_v4().to_string();
    // The `uuid` crate parses this form too, and a secret can have it.
    let digits = uuid::Uuid::new_v4().simple().to_string();
    let other = format!("audit_{}", uuid::Uuid::new_v4().simple());
    let (status, body) = send_request(
        build_router(state.clone()),
        axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {admin}"))
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::json!({ "name": other }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body:?}");

    let public = Some("public");
    // Method, path of the caller, path of the row and tenant of the row.
    let refused = [
        (
            "DELETE",
            format!("/v1/tenants/public/keys/{PASTED}?token={PASTED}"),
            "/v1/tenants/public/keys/{key_id}".to_string(),
            public,
        ),
        (
            "DELETE",
            format!("/v1/tenants/public/keys/{digits}"),
            "/v1/tenants/public/keys/{key_id}".to_string(),
            public,
        ),
        (
            "DELETE",
            format!("/v1/tenants/public/keys/{id}"),
            format!("/v1/tenants/public/keys/{id}"),
            public,
        ),
        // A tenant that exists: its admin sees the attempt.
        (
            "DELETE",
            format!("/v1/tenants/{other}/keys/{id}"),
            format!("/v1/tenants/{other}/keys/{id}"),
            Some(other.as_str()),
        ),
        (
            "DELETE",
            format!("/v1/tenants/{PASTED}/keys/{id}"),
            format!("/v1/tenants/{{tenant_id}}/keys/{id}"),
            None,
        ),
        (
            "DELETE",
            format!("/v1/tenants/{PASTED}"),
            "/v1/tenants/{schema_name}".to_string(),
            None,
        ),
        (
            "DELETE",
            format!("/v1/auth/keys/{PASTED}"),
            "/v1/auth/keys/{key_id}".to_string(),
            None,
        ),
        (
            "DELETE",
            format!("/v1/tenants/public/secrets/{PASTED}"),
            "/v1/tenants/public/secrets/{name}".to_string(),
            public,
        ),
        // An ID outside of an ID parameter is text of the caller.
        (
            "DELETE",
            format!("/v1/tenants/public/secrets/{id}"),
            "/v1/tenants/public/secrets/{name}".to_string(),
            public,
        ),
        (
            "DELETE",
            format!("/v1/tenants/public/pools/{PASTED}"),
            "/v1/tenants/public/pools/{pool}".to_string(),
            public,
        ),
        (
            "DELETE",
            format!("/v1/tenants/public/package-sources/{PASTED}"),
            "/v1/tenants/public/package-sources/{name}".to_string(),
            public,
        ),
        (
            "POST",
            format!("/v1/tenants/public/workflows/{PASTED}/execute"),
            "/v1/tenants/public/workflows/{name}/execute".to_string(),
            public,
        ),
        (
            "POST",
            format!("/v1/health/reactors/{PASTED}/fire"),
            "/v1/health/reactors/{name}/fire".to_string(),
            public,
        ),
        (
            "GET",
            format!("/v1/ws/accumulator/{PASTED}?token={PASTED}"),
            "/v1/ws/accumulator/{name}".to_string(),
            public,
        ),
    ];

    let log = LogBuffer::default();
    {
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
            .finish();
        let _log = tracing::subscriber::set_default(subscriber);
        for (method, path, ..) in &refused {
            let (status, body) =
                send_request(build_router(state.clone()), authed(method, path, &reader)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body:?}");
        }
        // No such route, and a request with no valid key.
        let no_route = authed("GET", &format!("/v1/no-such-route/{PASTED}"), &reader);
        let (status, _) = send_request(build_router(state.clone()), no_route).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let no_key = authed("GET", &format!("/v1/tenants/{PASTED}/keys"), "not-a-key");
        let (status, _) = send_request(build_router(state.clone()), no_key).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(
        log.contains("path=/v1/tenants/{tenant_id}/keys/{key_id}"),
        "{log}"
    );
    assert!(log.contains("path=(no route)"), "{log}");
    assert!(!log.contains(PASTED), "{log}");
    assert!(!log.contains(&digits), "{log}");

    let (status, body) = send_request(
        build_router(state.clone()),
        authed("GET", &format!("/v1/audit?actor={name}&limit=200"), &admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    let mut rows = body["items"].as_array().cloned().expect("items");
    rows.reverse();
    assert_eq!(rows.len(), refused.len(), "rows: {rows:#?}");
    for (row, (method, path, recorded, tenant)) in rows.iter().zip(&refused) {
        assert_eq!(row["outcome"], "denied", "{method} {path}: {row}");
        assert_eq!(row["detail"]["path"], recorded.as_str(), "{method} {path}");
        assert_eq!(row["tenant_id"].as_str(), *tenant, "{method} {path}");
        assert!(!row.to_string().contains(PASTED), "{row}");
        assert!(!row.to_string().contains(&digits), "{row}");
    }

    let remove = authed("DELETE", &format!("/v1/tenants/{other}"), &admin);
    let (status, body) = send_request(build_router(state.clone()), remove).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
}
