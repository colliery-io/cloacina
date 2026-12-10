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

//! The package sources of a tenant through the router (CLOACINA-T-1483).
//!
//! - Set, list and remove.
//! - The server encrypts the credential at rest. No answer and no audit row
//!   holds it.
//! - The routes are for the tenant admin and the platform admin.
//! - The build side reads the tenant's own sources only.
//! - Tenant removal deletes them.
//!
//! They need Postgres, like the other router tests of this crate.

use super::*;

use base64::Engine as _;
use cloacina::security::KEK_ENV_VAR;

use crate::actuator::compiler::{AdminPackageSources, PackageSourceReader};

const TOKEN: &str = "t1483-git-token-value";
const REGISTRY_TOKEN: &str = "t1483-registry-token-value";
const PASSWORD: &str = "t1483-python-password";
const KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nt1483-private-key-body\n-----END OPENSSH PRIVATE KEY-----\n";
const CREDENTIALS: [&str; 4] = [TOKEN, REGISTRY_TOKEN, PASSWORD, "t1483-private-key-body"];

fn set_kek(bytes: [u8; 32]) {
    // FIXME: Audit that the environment access only happens in single-threaded code.
    unsafe {
        std::env::set_var(
            KEK_ENV_VAR,
            base64::engine::general_purpose::STANDARD.encode(bytes),
        )
    };
}

fn unset_kek() {
    // FIXME: Audit that the environment access only happens in single-threaded code.
    unsafe { std::env::remove_var(KEK_ENV_VAR) };
}

async fn make_tenant(cleanup: &Cleanup, state: &AppState, label: &str) -> String {
    let name = cleanup.tenant(&format!(
        "t1483_{}_{}",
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

async fn clean_up(state: &AppState, tenant: &str) {
    state.tenant_databases.evict(tenant).await;
    let _ = cloacina::database::DatabaseAdmin::new(state.database.clone())
        .remove_tenant(tenant, tenant)
        .await;
}

async fn call(
    state: &AppState,
    method: &str,
    token: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let builder = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"));
    let req = match body {
        Some(b) => builder
            .header("Content-Type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    send_request(build_router(state.clone()), req).await
}

fn sources_uri(tenant: &str) -> String {
    format!("/v1/tenants/{tenant}/package-sources")
}

fn source_uri(tenant: &str, name: &str) -> String {
    format!("/v1/tenants/{tenant}/package-sources/{name}")
}

/// One source of each kind, each with its credential.
fn each_kind() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        (
            "corp-git",
            serde_json::json!({ "kind": "git_https", "host": "git.example.com", "token": TOKEN }),
        ),
        (
            "corp-ssh",
            serde_json::json!({
                "kind": "git_ssh",
                "host": "ssh.example.com",
                "private_key": KEY,
                "known_hosts": "ssh.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample",
            }),
        ),
        (
            "corp-reg",
            serde_json::json!({
                "kind": "cargo_registry",
                "url": "sparse+https://cargo.example.com/index/",
                "token": REGISTRY_TOKEN,
            }),
        ),
        (
            "corp-py",
            serde_json::json!({
                "kind": "python_index",
                "url": "https://pypi.example.com/simple",
                "username": "robin",
                "password": PASSWORD,
            }),
        ),
    ]
}

fn assert_no_credential(text: &str) {
    for value in CREDENTIALS {
        assert!(!text.contains(value), "a credential shows: {text}");
    }
}

/// A tenant admin sets one source of each kind, lists them, and removes one.
/// No answer and no audit row holds a credential, and the stored row holds
/// it encrypted only. Another tenant sees none of them.
#[tokio::test]
#[serial]
async fn a_tenant_admin_sets_lists_and_removes_its_sources() {
    set_kek([3u8; 32]);
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let a = make_tenant(&cleanup, &state, "seta").await;
    let b = make_tenant(&cleanup, &state, "setb").await;
    let admin_a = create_tenant_api_key(&state, &a, "admin").await;
    let admin_b = create_tenant_api_key(&state, &b, "admin").await;

    for (name, body) in each_kind() {
        let (status, answer) =
            call(&state, "PUT", &admin_a, &source_uri(&a, name), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{name}: {answer:?}");
        assert_eq!(answer["name"], name);
        assert_eq!(answer["has_credential"], true, "{answer:?}");
        assert_no_credential(&answer.to_string());
    }
    // A URL alone: no credential.
    let (status, answer) = call(
        &state,
        "PUT",
        &admin_a,
        &source_uri(&a, "vpc-reg"),
        Some(serde_json::json!({ "kind": "cargo_registry", "url": "https://cargo.internal.example.com/index" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer:?}");
    assert_eq!(answer["has_credential"], false);

    let (status, list) = call(&state, "GET", &admin_a, &sources_uri(&a), None).await;
    assert_eq!(status, StatusCode::OK, "{list:?}");
    let names: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["corp-git", "corp-py", "corp-reg", "corp-ssh", "vpc-reg"]
    );
    assert_no_credential(&list.to_string());

    // The stored rows hold no credential in plain text.
    let rows = cloacina::dal::DAL::new(state.database.clone())
        .tenant_package_sources()
        .list(&a)
        .await
        .unwrap();
    for row in &rows {
        assert_no_credential(&row.settings);
        if let Some(sealed) = &row.encrypted_credential {
            assert_no_credential(&String::from_utf8_lossy(sealed));
        }
    }

    // Another tenant sees none of them.
    let (_, list) = call(&state, "GET", &admin_b, &sources_uri(&b), None).await;
    assert_eq!(list["items"], serde_json::json!([]), "{list:?}");

    // A second Python index of another name clashes.
    let (status, answer) = call(
        &state,
        "PUT",
        &admin_a,
        &source_uri(&a, "py2"),
        Some(serde_json::json!({ "kind": "python_index", "url": "https://pypi2.example.com/simple" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer:?}");
    assert_eq!(answer["code"], "package_source_conflict");

    // A bad request names the field, never the value.
    let (status, answer) = call(
        &state,
        "PUT",
        &admin_a,
        &source_uri(&a, "bad"),
        Some(serde_json::json!({ "kind": "git_https", "host": "git.example.com", "token": format!("{TOKEN}\nmore") })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer:?}");
    assert_eq!(answer["code"], "invalid_package_source");
    assert_no_credential(&answer.to_string());

    // Remove one; a second removal is 404.
    let (status, answer) = call(
        &state,
        "DELETE",
        &admin_a,
        &source_uri(&a, "corp-git"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer:?}");
    assert_eq!(
        answer,
        serde_json::json!({ "status": "deleted", "name": "corp-git" })
    );
    let (status, answer) = call(
        &state,
        "DELETE",
        &admin_a,
        &source_uri(&a, "corp-git"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer:?}");
    assert_eq!(answer["code"], "package_source_not_found");

    // The audit record names the sources, never a credential.
    let (status, audit) = call(
        &state,
        "GET",
        &admin_a,
        &format!("/v1/tenants/{a}/audit"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{audit:?}");
    let actions: Vec<&str> = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(actions.contains(&"package_source.set"), "{actions:?}");
    assert!(actions.contains(&"package_source.delete"), "{actions:?}");
    assert_no_credential(&audit.to_string());

    clean_up(&state, &a).await;
    clean_up(&state, &b).await;
    unset_kek();
}

/// With no secrets key, the server refuses a credential with 503, and
/// stores a URL alone.
#[tokio::test]
#[serial]
async fn with_no_secrets_key_only_a_url_is_stored() {
    unset_kek();
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let a = make_tenant(&cleanup, &state, "nokek").await;
    let admin = create_tenant_api_key(&state, &a, "admin").await;

    let (name, body) = each_kind().remove(0);
    let (status, answer) = call(&state, "PUT", &admin, &source_uri(&a, name), Some(body)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer:?}");
    assert_eq!(answer["code"], "secrets_not_configured");
    let (status, answer) = call(
        &state,
        "PUT",
        &admin,
        &source_uri(&a, "vpc-py"),
        Some(serde_json::json!({ "kind": "python_index", "url": "http://pypi.internal.example.com/simple" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer:?}");

    clean_up(&state, &a).await;
}

/// Only a tenant admin of the tenant, or a platform admin, reads or sets the
/// sources.
#[tokio::test]
#[serial]
async fn only_the_tenant_admin_and_the_platform_admin_reach_the_sources() {
    unset_kek();
    let state = test_state().await;
    let platform = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = make_tenant(&cleanup, &state, "authza").await;
    let b = make_tenant(&cleanup, &state, "authzb").await;
    let body =
        serde_json::json!({ "kind": "cargo_registry", "url": "https://cargo.example.com/index" });

    for token in [
        create_tenant_api_key(&state, &a, "write").await,
        create_tenant_api_key(&state, &a, "read").await,
        create_tenant_api_key(&state, &b, "admin").await,
    ] {
        let (status, answer) = call(
            &state,
            "PUT",
            &token,
            &source_uri(&a, "reg"),
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer:?}");
        let (status, answer) = call(&state, "GET", &token, &sources_uri(&a), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer:?}");
        let (status, answer) = call(&state, "DELETE", &token, &source_uri(&a, "reg"), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer:?}");
    }
    let (status, answer) = call(&state, "PUT", &platform, &source_uri(&a, "reg"), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{answer:?}");

    clean_up(&state, &a).await;
    clean_up(&state, &b).await;
}

/// The build side reads the tenant's own sources with their credentials, in
/// the shape of the Secret. It never gives one tenant the sources of
/// another. Another secrets key reads no credential. Tenant removal deletes
/// the rows.
#[tokio::test]
#[serial]
async fn the_build_side_reads_the_tenants_own_sources_and_removal_deletes_them() {
    set_kek([5u8; 32]);
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let a = make_tenant(&cleanup, &state, "reada").await;
    let b = make_tenant(&cleanup, &state, "readb").await;
    let admin_a = create_tenant_api_key(&state, &a, "admin").await;
    for (name, body) in each_kind() {
        let (status, answer) =
            call(&state, "PUT", &admin_a, &source_uri(&a, name), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{answer:?}");
    }

    let reader = AdminPackageSources::new(state.database.clone());
    let sources = reader.sources(&a).await.unwrap();
    assert_eq!(sources.len(), 4);
    let data = crate::package_sources::secret_data(
        &a,
        &sources,
        Some("https://mirror.example.com/simple"),
    );
    assert!(data[crate::package_sources::KEY_GIT_CREDENTIALS].contains(TOKEN));
    assert!(data[crate::package_sources::KEY_CARGO_CREDENTIALS].contains(REGISTRY_TOKEN));
    assert!(data[crate::package_sources::KEY_PYTHON_INDEX_URL].contains(PASSWORD));
    assert_eq!(data["ssh-key-ssh.example.com"], KEY);
    assert!(reader.sources(&b).await.unwrap().is_empty());
    let data_b =
        crate::package_sources::secret_data(&b, &[], Some("https://mirror.example.com/simple"));
    assert!(data_b.values().all(String::is_empty), "{data_b:?}");

    // Another key: the error names the source, never a value.
    set_kek([6u8; 32]);
    let err = reader.sources(&a).await.unwrap_err().to_string();
    assert!(err.contains("does not decrypt"), "{err}");
    assert_no_credential(&err);
    set_kek([5u8; 32]);

    clean_up(&state, &a).await;
    let rows = cloacina::dal::DAL::new(state.database.clone())
        .tenant_package_sources()
        .list(&a)
        .await
        .unwrap();
    assert!(rows.is_empty(), "{rows:?}");

    clean_up(&state, &b).await;
    unset_kek();
}
