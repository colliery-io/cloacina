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

//! Workflow secrets of the tenants file (CLOACINA-T-1518). They need
//! Postgres, like the other tests of this crate.
//!
//! - The apply writes, changes and deletes the rows of
//!   `workflow_secret_refs` to match the file; an undeclared tenant keeps
//!   its rows, marked not declared.
//! - A name that a stored secret has is a conflict. The apply skips that
//!   entry and applies the others. `POST .../secrets` refuses the name of a
//!   workflow secret with 409.
//! - `GET .../secrets` lists them with `kind: "kubernetes"`, no value.
//! - A task in the server process reads the mounted files for a permitted
//!   package only, with no KEK.

use super::*;

use crate::secrets::RunnerSecretResolver;
use crate::tenants_file::reconcile::{Outcome, pass};
use crate::tenants_file::watch::digest;
use base64::Engine as _;
use cloacina::SecretResolver;
use cloacina::SecretResolverError;
use cloacina::security::{KEK_ENV_VAR, SecretStore, tenant_org_id};

fn dal(state: &AppState) -> cloacina::dal::DAL {
    cloacina::dal::DAL::new(state.database.clone())
}

/// A tenant name of this test, held by `cleanup`.
fn tenant(cleanup: &Cleanup, label: &str) -> String {
    cleanup.tenant(&format!(
        "t1518_{label}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ))
}

/// A tenants file with `tenants` (YAML, indented by two spaces).
fn file(tenants: &str) -> String {
    format!("apiVersion: cloacina.io/v1\nkind: Tenants\nallow_empty: true\ntenants:\n{tenants}")
}

async fn apply(state: &AppState, text: &str) -> Outcome {
    pass(state, text.as_bytes(), &digest(text.as_bytes())).await
}

/// The rows of `tenant`: `(name, k8s_secret, packages, declared)`.
async fn rows(state: &AppState, tenant: &str) -> Vec<(String, String, Vec<String>, bool)> {
    dal(state)
        .workflow_secret_refs(tenant)
        .list()
        .await
        .expect("rows")
        .into_iter()
        .map(|r| (r.name, r.k8s_secret, r.packages, r.declared))
        .collect()
}

async fn send(
    state: &AppState,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"));
    let body = match body {
        Some(b) => {
            request = request.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    send_request(build_router(state.clone()), request.body(body).unwrap()).await
}

/// Delete `tenant` through the API. The API refuses to delete a declared
/// tenant (CLOACINA-T-1516), so the helper first marks it undeclared, as an
/// apply of a file without it would.
async fn delete_tenant(state: &AppState, token: &str, tenant: &str) {
    dal(state)
        .tenant_declarations()
        .undeclare(tenant, None)
        .await
        .expect("undeclare");
    let (status, body) = send(
        state,
        token,
        "DELETE",
        &format!("/v1/tenants/{tenant}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "delete {tenant}: {body:?}");
}

fn kek() -> Vec<u8> {
    vec![0x5a; 32]
}

/// The apply writes a row per workflow secret of the file. It changes a row
/// whose Secret or packages change, and deletes a row that the file drops.
/// It writes nothing for a row that is the same. A tenant taken out of the
/// file keeps its rows, marked not declared.
#[tokio::test]
#[serial]
async fn the_apply_fills_updates_and_removes_workflow_secret_refs() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "fill");

    let first = file(&format!(
        "  - name: {a}\n    workflow_secrets:\n      - name: orders-db\n        secret: \
         orders-db-prod\n        packages: [orders_etl]\n      - name: stripe\n        secret: \
         stripe-key\n        packages: [billing, orders_etl]\n"
    ));
    let out = apply(&state, &first).await;
    assert!(matches!(out, Outcome::Applied(_)), "{out:?}");
    assert_eq!(
        rows(&state, &a).await,
        vec![
            (
                "orders-db".into(),
                "orders-db-prod".into(),
                vec!["orders_etl".into()],
                true
            ),
            (
                "stripe".into(),
                "stripe-key".into(),
                vec!["billing".into(), "orders_etl".into()],
                true
            ),
        ]
    );
    let stamp = |rows: &[cloacina::dal::unified::workflow_secret_refs::WorkflowSecretRef],
                 name: &str| {
        rows.iter()
            .find(|r| r.name == name)
            .map(|r| r.updated_at)
            .unwrap()
    };
    let before = dal(&state).workflow_secret_refs(&a).list().await.unwrap();

    // A second file: orders-db gets another package, stripe goes, a new
    // entry comes. The audit row names the fields, not the Secrets.
    let second = file(&format!(
        "  - name: {a}\n    workflow_secrets:\n      - name: orders-db\n        secret: \
         orders-db-prod\n        packages: [orders_etl, reports]\n      - name: warehouse\n        \
         secret: wh\n        packages: [reports]\n"
    ));
    let out = apply(&state, &second).await;
    let Outcome::Applied(report) = &out else {
        panic!("{out:?}");
    };
    assert_eq!(report.updated, vec![a.clone()]);
    assert_eq!(
        rows(&state, &a).await,
        vec![
            (
                "orders-db".into(),
                "orders-db-prod".into(),
                vec!["orders_etl".into(), "reports".into()],
                true
            ),
            (
                "warehouse".into(),
                "wh".into(),
                vec!["reports".into()],
                true
            ),
        ]
    );
    let update = dal(&state)
        .audit_events()
        .list(cloacina::dal::unified::audit_events::AuditEventFilter {
            tenant_id: Some(a.clone()),
            action: Some("tenant.update".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(update.len(), 1);
    assert_eq!(
        update[0].detail["fields"],
        serde_json::json!([
            "workflow_secrets.stripe",
            "workflow_secrets.orders-db",
            "workflow_secrets.warehouse"
        ])
    );

    // The same values again: no row is written.
    let after = dal(&state).workflow_secret_refs(&a).list().await.unwrap();
    let report = crate::tenants_file::reconcile::apply(
        &state,
        &crate::tenants_file::parse_and_validate(&second, &Default::default()).unwrap(),
        &digest(second.as_bytes()),
    )
    .await;
    assert!(
        report.updated.is_empty() && report.failed.is_empty(),
        "{report:?}"
    );
    let again = dal(&state).workflow_secret_refs(&a).list().await.unwrap();
    assert_eq!(stamp(&again, "orders-db"), stamp(&after, "orders-db"));
    assert_ne!(stamp(&after, "orders-db"), stamp(&before, "orders-db"));

    // The tenant leaves the file: its rows stay, not declared.
    let out = apply(&state, &file("")).await;
    assert!(matches!(out, Outcome::Applied(_)), "{out:?}");
    let kept = rows(&state, &a).await;
    assert_eq!(kept.len(), 2);
    assert!(kept.iter().all(|r| !r.3), "{kept:?}");

    // Back in the file with no workflow secret: the rows go.
    let out = apply(&state, &file(&format!("  - name: {a}\n"))).await;
    assert!(matches!(out, Outcome::Applied(_)), "{out:?}");
    assert!(rows(&state, &a).await.is_empty());

    delete_tenant(&state, &token, &a).await;
}

/// The apply skips a workflow secret whose name a stored secret of the
/// tenant has. It applies the other entries, and the report names it. When the
/// stored secret goes, the next apply writes it. A stored secret cannot take
/// the name of a workflow secret: 409 `declared_in_tenants_file` while the
/// file declares it (CLOACINA-T-1516), 409 `workflow_secret_exists` after.
#[tokio::test]
#[serial]
async fn a_name_of_a_stored_secret_is_a_conflict() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "conflict");

    // The tenant, made through the file, then a stored secret `orders-db`.
    let out = apply(&state, &file(&format!("  - name: {a}\n"))).await;
    assert!(matches!(out, Outcome::Applied(_)), "{out:?}");
    let tenant_db = state
        .tenant_databases
        .resolve(&a, &state.database)
        .await
        .unwrap();
    let store = SecretStore::new(cloacina::dal::DAL::new(tenant_db));
    store
        .create_secret(
            tenant_org_id(&a),
            "orders-db",
            &[("password".to_string(), "stored-value".to_string())].into(),
            &kek(),
        )
        .await
        .unwrap();

    let text = file(&format!(
        "  - name: {a}\n    workflow_secrets:\n      - name: orders-db\n        secret: \
         orders-db-prod\n        packages: [orders_etl]\n      - name: stripe\n        secret: \
         stripe-key\n        packages: [billing]\n"
    ));
    let out = apply(&state, &text).await;
    let Outcome::Failed(report) = &out else {
        panic!("{out:?}");
    };
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.failed[0].0, a);
    assert!(report.failed[0].1.contains("'orders-db'"), "{report:?}");
    assert!(report.failed[0].1.contains("stored secret"), "{report:?}");
    let names: Vec<String> = rows(&state, &a).await.into_iter().map(|r| r.0).collect();
    assert_eq!(names, vec!["stripe".to_string()]);
    let status = dal(&state)
        .tenant_declarations()
        .file_state()
        .await
        .unwrap()
        .unwrap();
    assert!(
        status
            .errors
            .iter()
            .flatten()
            .any(|e| e.contains("orders-db")),
        "{status:?}"
    );

    // The stored secret goes: the next read applies the entry.
    store
        .delete_secret(tenant_org_id(&a), "orders-db")
        .await
        .unwrap();
    let out = apply(&state, &text).await;
    assert!(matches!(out, Outcome::Applied(_)), "{out:?}");
    let names: Vec<String> = rows(&state, &a).await.into_iter().map(|r| r.0).collect();
    assert_eq!(names, vec!["orders-db".to_string(), "stripe".to_string()]);

    // Now a stored secret of that name is refused.
    // SAFETY: a serial test; the variable is removed before it ends.
    unsafe {
        std::env::set_var(
            KEK_ENV_VAR,
            base64::engine::general_purpose::STANDARD.encode(kek()),
        )
    };
    let (status, body) = send(
        &state,
        &token,
        "POST",
        &format!("/v1/tenants/{a}/secrets"),
        Some(serde_json::json!({ "name": "orders-db", "fields": { "password": "x" } })),
    )
    .await;
    let (rotate, rotated) = send(
        &state,
        &token,
        "PUT",
        &format!("/v1/tenants/{a}/secrets/orders-db"),
        Some(serde_json::json!({ "fields": { "password": "x" } })),
    )
    .await;
    let (other, _) = send(
        &state,
        &token,
        "POST",
        &format!("/v1/tenants/{a}/secrets"),
        Some(serde_json::json!({ "name": "other", "fields": { "password": "x" } })),
    )
    .await;
    // Out of the file: the rows stay, not declared. The name is still not
    // free for a stored secret.
    let out = apply(&state, &file("")).await;
    assert!(matches!(out, Outcome::Applied(_)), "{out:?}");
    let (after, after_body) = send(
        &state,
        &token,
        "POST",
        &format!("/v1/tenants/{a}/secrets"),
        Some(serde_json::json!({ "name": "orders-db", "fields": { "password": "x" } })),
    )
    .await;
    // SAFETY: as above.
    unsafe { std::env::remove_var(KEK_ENV_VAR) };
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "declared_in_tenants_file", "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("the secret 'orders-db'"),
        "{body}"
    );
    assert_eq!(rotate, StatusCode::CONFLICT, "{rotated}");
    assert_eq!(rotated["code"], "declared_in_tenants_file", "{rotated}");
    assert_eq!(other, StatusCode::CREATED);
    assert_eq!(after, StatusCode::CONFLICT, "{after_body}");
    assert_eq!(after_body["code"], "workflow_secret_exists", "{after_body}");

    delete_tenant(&state, &token, &a).await;
}

/// `GET .../secrets` lists each workflow secret with `kind: "kubernetes"`,
/// its Kubernetes Secret and its packages, with no KEK on the server. The
/// answer holds no field name and no value.
#[tokio::test]
#[serial]
async fn the_list_shows_workflow_secrets_without_a_value() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "list");
    let text = file(&format!(
        "  - name: {a}\n    workflow_secrets:\n      - name: orders-db\n        secret: \
         orders-db-prod\n        packages: [orders_etl]\n"
    ));
    assert!(matches!(apply(&state, &text).await, Outcome::Applied(_)));

    // SAFETY: a serial test; no KEK, as on a server with none.
    unsafe { std::env::remove_var(KEK_ENV_VAR) };
    let (status, body) = send(
        &state,
        &token,
        "GET",
        &format!("/v1/tenants/{a}/secrets"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["name"], "orders-db");
    assert_eq!(items[0]["kind"], "kubernetes");
    assert_eq!(items[0]["k8s_secret"], "orders-db-prod");
    assert_eq!(items[0]["packages"], serde_json::json!(["orders_etl"]));
    assert_eq!(items[0]["field_names"], serde_json::json!([]));

    delete_tenant(&state, &token, &a).await;
}

/// A task in the server process (single trust) gets a workflow secret from
/// the files below the root. It needs no KEK. Only a package of the list
/// gets it. With no files there, the message names the secret and the path.
/// For a stored secret with no KEK, the message names the KEK.
#[tokio::test]
#[serial]
async fn a_task_in_the_server_process_reads_the_mount_for_its_package_only() {
    const CANARY: &str = "canary-in-process-t1518";
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "inproc");
    let text = file(&format!(
        "  - name: {a}\n    workflow_secrets:\n      - name: orders-db\n        secret: \
         orders-db-prod\n        packages: [orders_etl]\n      - name: absent\n        secret: \
         absent\n        packages: [orders_etl]\n"
    ));
    assert!(matches!(apply(&state, &text).await, Outcome::Applied(_)));

    let root = std::env::temp_dir().join(format!("t1518-root-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("orders-db")).unwrap();
    std::fs::write(root.join("orders-db").join("password"), CANARY).unwrap();

    // SAFETY: a serial test; no KEK.
    unsafe { std::env::remove_var(KEK_ENV_VAR) };
    let tenant_db = state
        .tenant_databases
        .resolve(&a, &state.database)
        .await
        .unwrap();
    let resolver = RunnerSecretResolver::new(tenant_db, None, root.clone());

    let value = resolver
        .resolve_for_package("orders-db", "orders_etl")
        .await
        .unwrap();
    assert_eq!(value.get("password").map(String::as_str), Some(CANARY));

    let refused = resolver
        .resolve_for_package("orders-db", "billing")
        .await
        .unwrap_err();
    let SecretResolverError::NotGranted(message) = refused else {
        panic!("{refused:?}");
    };
    assert!(message.contains("`billing`"), "{message}");
    assert!(!message.contains(CANARY));

    // No package known (an unrestricted resolve): refused.
    assert!(matches!(
        resolver.resolve("orders-db").await,
        Err(SecretResolverError::NotGranted(_))
    ));

    let missing = resolver
        .resolve_for_package("absent", "orders_etl")
        .await
        .unwrap_err();
    let text = missing.to_string();
    assert!(text.contains("absent"), "{text}");
    assert!(
        text.contains(&root.join("absent").display().to_string()),
        "{text}"
    );

    let stored = resolver
        .resolve_for_package("other", "orders_etl")
        .await
        .unwrap_err();
    assert!(
        stored.to_string().contains("CLOACINA_SECRET_KEK"),
        "{stored}"
    );

    std::fs::remove_dir_all(&root).ok();
    delete_tenant(&state, &token, &a).await;
}
