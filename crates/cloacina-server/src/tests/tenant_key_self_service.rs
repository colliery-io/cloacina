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

//! A tenant admin manages the keys of its tenant through the routes that
//! `cloacinactl key list --tenant` and `key revoke --tenant` call
//! (CLOACINA-T-1199). The platform route answers it 403. These tests need
//! Postgres, like the other router tests of this crate.

use super::*;
use cloacina_service_dal::ServiceDal;

fn request(method: &str, uri: &str, token: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

/// The key of `name` in a list answer.
fn key_named<'a>(body: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    body["items"]
        .as_array()
        .and_then(|items| items.iter().find(|k| k["name"] == name))
}

/// CLOACINA-T-1199: a tenant admin key lists the keys of its tenant and
/// revokes one of them through the tenant routes. `GET /v1/auth/keys` and
/// `DELETE /v1/auth/keys/{id}`, the routes that the CLI called before, answer
/// it 403.
#[tokio::test]
#[serial]
async fn t1199_a_tenant_admin_lists_and_revokes_a_key_of_its_tenant() {
    let state = test_state().await;
    let tenant = format!("t1199_{}", uuid::Uuid::new_v4().simple());
    let admin = create_tenant_api_key(&state, &tenant, "admin").await;
    let name = format!("t1199-ci-{}", uuid::Uuid::new_v4().simple());
    let (_, hash) = cloacina::security::api_keys::generate_api_key();
    let target = cloacina::dal::DAL::new(state.database.clone())
        .api_keys()
        .create_key(&hash, &name, Some(&tenant), false, "write")
        .await
        .expect("create the key to revoke")
        .id;
    let app = build_router(state);

    // The platform routes refuse a tenant admin.
    let (status, body) = send_request(app.clone(), request("GET", "/v1/auth/keys", &admin)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = send_request(
        app.clone(),
        request("DELETE", &format!("/v1/auth/keys/{target}"), &admin),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // The tenant routes serve it.
    let keys = format!("/v1/tenants/{tenant}/keys");
    let (status, body) = send_request(app.clone(), request("GET", &keys, &admin)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let key = key_named(&body, &name).unwrap_or_else(|| panic!("no key {name}: {body}"));
    assert_eq!(key["id"], target.to_string());
    assert_eq!(key["revoked"], false);

    let (status, body) = send_request(
        app.clone(),
        request("DELETE", &format!("{keys}/{target}"), &admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "revoked");

    let (status, body) = send_request(app.clone(), request("GET", &keys, &admin)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let key = key_named(&body, &name).unwrap_or_else(|| panic!("no key {name}: {body}"));
    assert_eq!(key["revoked"], true, "{body}");
}
