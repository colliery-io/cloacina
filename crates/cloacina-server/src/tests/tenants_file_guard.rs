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

//! The API refuses writes to the fields that the tenants file declares
//! (CLOACINA-T-1516). They need Postgres, like the other tests of this
//! crate. The key of the tests is a platform admin key: the guard refuses it
//! too.
//!
//! - Each guarded route answers `409 declared_in_tenants_file` for a
//!   declared tenant, and works for a tenant that the API manages.
//! - A pool of a declared tenant that no file declares stays writable.
//! - A tenant that the file no longer lists is API-managed again, and its
//!   delete works.
//! - The tenant and pool answers give `managed_by`.
//! - The reconciler still applies the file to a declared tenant.

use super::*;

use crate::tenants_file::reconcile::{Outcome, pass};
use crate::tenants_file::watch::digest;

/// A tenant name of this test, held by `cleanup`.
fn tenant(cleanup: &Cleanup, label: &str) -> String {
    cleanup.tenant(&format!(
        "t1516_{label}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ))
}

/// A tenants file with `tenants` (YAML, indented by two spaces).
fn file(tenants: &str) -> String {
    format!("apiVersion: cloacina.io/v1\nkind: Tenants\nallow_empty: true\ntenants:\n{tenants}")
}

async fn apply(state: &AppState, text: &str) {
    let outcome = pass(state, text.as_bytes(), &digest(text.as_bytes())).await;
    let Outcome::Applied(report) = &outcome else {
        panic!("{outcome:?}");
    };
    assert!(report.failed.is_empty(), "{report:?}");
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

/// The writes of the guarded routes on `t`, with the pool `pool` of `t`.
fn writes(t: &str, pool: &str) -> Vec<(&'static str, String, Option<serde_json::Value>)> {
    vec![
        (
            "POST",
            format!("/v1/tenants/{t}/limits"),
            Some(serde_json::json!({ "max_agents": 5 })),
        ),
        ("DELETE", format!("/v1/tenants/{t}/limits"), None),
        (
            "PATCH",
            format!("/v1/tenants/{t}/settings"),
            Some(serde_json::json!({ "refuse_dirty_packages": true })),
        ),
        (
            "PUT",
            format!("/v1/tenants/{t}/pools/{pool}"),
            Some(serde_json::json!({ "max_agents": 0, "max_concurrency": 3 })),
        ),
        ("DELETE", format!("/v1/tenants/{t}/pools/{pool}"), None),
    ]
}

fn assert_refused(status: StatusCode, body: &serde_json::Value, what: &str, names: &[&str]) {
    assert_eq!(status, StatusCode::CONFLICT, "{what}: {body:?}");
    assert_eq!(body["code"], "declared_in_tenants_file", "{what}: {body:?}");
    let message = body["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("is declared in the tenants file"),
        "{what}: {message}"
    );
    for name in names {
        assert!(message.contains(&format!("'{name}'")), "{what}: {message}");
    }
}

/// Each guarded route answers 409 for a declared tenant and leaves the
/// stored value as it is. The same writes work for a tenant that the API
/// made.
#[tokio::test]
#[serial]
async fn each_guarded_route_refuses_a_declared_tenant_and_serves_an_api_tenant() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "declared");
    let b = tenant(&cleanup, "api");

    apply(
        &state,
        &file(&format!(
            "  - name: {a}\n    max_agents: 2\n    pools:\n      etl:\n        max_agents: 0\n"
        )),
    )
    .await;
    let (status, body) = send(
        &state,
        &token,
        "POST",
        "/v1/tenants",
        Some(serde_json::json!({ "name": b })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");

    for (method, uri, body) in writes(&a, "etl") {
        let (status, answer) = send(&state, &token, method, &uri, body).await;
        let names: &[&str] = if uri.contains("/pools/") {
            &[&a, "etl"]
        } else {
            &[&a]
        };
        assert_refused(status, &answer, &format!("{method} {uri}"), names);
    }
    // A new pool: the file lists the pools of a declared tenant.
    let (status, answer) = send(
        &state,
        &token,
        "PUT",
        &format!("/v1/tenants/{a}/pools/fresh"),
        Some(serde_json::json!({ "max_agents": 0 })),
    )
    .await;
    assert_refused(status, &answer, "PUT a new pool", &[&a, "fresh"]);
    // Create of a declared name, and delete of a declared tenant.
    let (status, answer) = send(
        &state,
        &token,
        "POST",
        "/v1/tenants",
        Some(serde_json::json!({ "name": a })),
    )
    .await;
    assert_refused(status, &answer, "POST /v1/tenants", &[&a]);
    let (status, answer) = send(&state, &token, "DELETE", &format!("/v1/tenants/{a}"), None).await;
    assert_refused(status, &answer, "DELETE the tenant", &[&a]);

    // Nothing changed.
    let d = cloacina::dal::DAL::new(state.database.clone());
    assert_eq!(
        d.agent_limits().get_tenant_limit(&a).await.unwrap(),
        Some(2)
    );
    assert!(
        !d.tenant_settings()
            .get(&a)
            .await
            .unwrap()
            .refuse_dirty_packages
    );
    assert!(d.agent_pools().get(&a, "etl").await.unwrap().is_some());
    assert!(d.agent_pools().get(&a, "fresh").await.unwrap().is_none());
    assert!(state.tenant_runners.contains(&a).await);

    // The API tenant: each write works.
    for (method, uri, body) in writes(&b, "etl") {
        let (status, answer) = send(&state, &token, method, &uri, body).await;
        assert!(
            status == StatusCode::OK || status == StatusCode::NO_CONTENT,
            "{method} {uri}: {status} {answer:?}"
        );
    }

    let (status, _) = send(&state, &token, "DELETE", &format!("/v1/tenants/{b}"), None).await;
    assert_eq!(status, StatusCode::OK);
    // Take the declared tenant out of the file, then delete it.
    apply(&state, &file("")).await;
    let (status, body) = send(&state, &token, "DELETE", &format!("/v1/tenants/{a}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
}

/// A pool of a declared tenant that no file declares stays writable: a pool
/// of an adopted tenant that the file does not list.
#[tokio::test]
#[serial]
async fn an_undeclared_pool_of_a_declared_tenant_stays_writable() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "adopted");

    let (status, body) = send(
        &state,
        &token,
        "POST",
        "/v1/tenants",
        Some(serde_json::json!({ "name": a })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let (status, body) = send(
        &state,
        &token,
        "PUT",
        &format!("/v1/tenants/{a}/pools/old"),
        Some(serde_json::json!({ "max_agents": 0 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["managed_by"], "api");

    apply(
        &state,
        &file(&format!(
            "  - name: {a}\n    pools:\n      etl:\n        max_agents: 0\n"
        )),
    )
    .await;

    let (status, body) = send(
        &state,
        &token,
        "PUT",
        &format!("/v1/tenants/{a}/pools/old"),
        Some(serde_json::json!({ "max_agents": 0, "max_concurrency": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let (status, body) = send(
        &state,
        &token,
        "DELETE",
        &format!("/v1/tenants/{a}/pools/old"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");
    let (status, body) = send(
        &state,
        &token,
        "DELETE",
        &format!("/v1/tenants/{a}/pools/etl"),
        None,
    )
    .await;
    assert_refused(status, &body, "DELETE etl", &[&a, "etl"]);

    apply(&state, &file("")).await;
    let (status, body) = send(&state, &token, "DELETE", &format!("/v1/tenants/{a}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
}

/// The tenant and pool answers give `managed_by`. A tenant that the file no
/// longer lists is API-managed again: the API writes it, and deletes it.
#[tokio::test]
#[serial]
async fn managed_by_shows_the_owner_and_an_undeclared_tenant_is_api_managed_again() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "shown");
    let b = tenant(&cleanup, "plain");

    apply(
        &state,
        &file(&format!(
            "  - name: {a}\n    pools:\n      default:\n        max_concurrency: 2\n      \
             etl:\n        max_agents: 0\n"
        )),
    )
    .await;
    let (status, _) = send(
        &state,
        &token,
        "POST",
        "/v1/tenants",
        Some(serde_json::json!({ "name": b })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = send(&state, &token, "GET", "/v1/tenants", None).await;
    assert_eq!(status, StatusCode::OK);
    let item = |name: &str| {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} in {body:?}"))
    };
    assert_eq!(item(&a)["managed_by"], "file");
    assert_eq!(item(&b)["managed_by"], "api");
    assert!(item(&a).get("undeclared_at").is_none());

    let (status, pools) = send(
        &state,
        &token,
        "GET",
        &format!("/v1/tenants/{a}/pools"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for pool in pools["items"].as_array().unwrap() {
        assert_eq!(pool["managed_by"], "file", "{pool:?}");
    }
    let (_, pool) = send(
        &state,
        &token,
        "GET",
        &format!("/v1/tenants/{b}/pools/default"),
        None,
    )
    .await;
    assert_eq!(pool["managed_by"], "api", "{pool:?}");

    // Out of the file: API-managed again.
    apply(&state, &file("")).await;
    let (_, body) = send(&state, &token, "GET", "/v1/tenants", None).await;
    let a_item = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == a.as_str())
        .cloned()
        .unwrap();
    assert_eq!(a_item["managed_by"], "api");
    assert!(a_item["undeclared_at"].is_string(), "{a_item:?}");
    let (status, body) = send(
        &state,
        &token,
        "PATCH",
        &format!("/v1/tenants/{a}/settings"),
        Some(serde_json::json!({ "refuse_dirty_packages": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let (status, body) = send(
        &state,
        &token,
        "PUT",
        &format!("/v1/tenants/{a}/pools/etl"),
        Some(serde_json::json!({ "max_agents": 0, "max_concurrency": 4 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["managed_by"], "api");

    for t in [&a, &b] {
        let (status, body) =
            send(&state, &token, "DELETE", &format!("/v1/tenants/{t}"), None).await;
        assert_eq!(status, StatusCode::OK, "{t}: {body:?}");
    }
}

/// The guard sits in the routes: the reconciler still writes a declared
/// tenant.
#[tokio::test]
#[serial]
async fn the_reconciler_still_writes_a_declared_tenant() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "again");

    apply(
        &state,
        &file(&format!(
            "  - name: {a}\n    max_agents: 2\n    pools:\n      etl:\n        max_agents: 0\n"
        )),
    )
    .await;
    apply(
        &state,
        &file(&format!(
            "  - name: {a}\n    max_agents: 4\n    refuse_dirty_packages: true\n    pools:\n      \
             etl:\n        max_agents: 0\n        max_concurrency: 3\n"
        )),
    )
    .await;
    let d = cloacina::dal::DAL::new(state.database.clone());
    assert_eq!(
        d.agent_limits().get_tenant_limit(&a).await.unwrap(),
        Some(4)
    );
    assert!(
        d.tenant_settings()
            .get(&a)
            .await
            .unwrap()
            .refuse_dirty_packages
    );
    let etl: serde_json::Value =
        serde_json::from_str(&d.agent_pools().get(&a, "etl").await.unwrap().unwrap()).unwrap();
    assert_eq!(etl["max_concurrency"], 3);

    apply(&state, &file("")).await;
    let (status, body) = send(&state, &token, "DELETE", &format!("/v1/tenants/{a}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
}
