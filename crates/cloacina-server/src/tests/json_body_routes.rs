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

//! Router tests of a JSON body that the server cannot read (CLOACINA-T-1240).
//! Bad JSON, a wrong type and no JSON content type get `400 invalid_request`.
//! A body over the limit gets `413 body_too_large`. Each answer uses the
//! `ApiError` envelope. The tests use a sample of routes. They need Postgres,
//! like the other router tests of this crate.

use super::*;

/// The routes of the sample, each with a body of the wrong type for it. The
/// requests stop at the body: the server makes no tenant, workflow or key.
const SAMPLE: [(&str, &str, &str); 3] = [
    ("POST", "/v1/tenants", r#"{"name": 5}"#),
    (
        "POST",
        "/v1/tenants/public/workflows/t1240-none/execute",
        r#"{"priority": "high"}"#,
    ),
    ("POST", "/v1/tenants/public/trusted-keys", r#"{"name": 5}"#),
];

async fn send_raw(
    state: &AppState,
    method: &str,
    uri: &str,
    token: &str,
    content_type: Option<&str>,
    body: String,
) -> (StatusCode, serde_json::Value) {
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"));
    if let Some(content_type) = content_type {
        req = req.header("Content-Type", content_type);
    }
    let req = req.body(Body::from(body)).unwrap();
    send_request(build_router(state.clone()), req).await
}

fn assert_envelope(
    route: &str,
    got: (StatusCode, serde_json::Value),
    status: StatusCode,
    code: &str,
) {
    let (got_status, body) = got;
    assert_eq!(got_status, status, "{route}: status; body {body}");
    assert_eq!(body["code"], code, "{route}: envelope code; body {body}");
    assert!(
        body["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{route}: envelope message; body {body}"
    );
}

#[tokio::test]
#[serial]
async fn bad_json_gets_the_envelope() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    for (method, uri, _) in SAMPLE {
        let got = send_raw(
            &state,
            method,
            uri,
            &token,
            Some("application/json"),
            "{not json".to_string(),
        )
        .await;
        assert_envelope(uri, got, StatusCode::BAD_REQUEST, "invalid_request");
    }
}

#[tokio::test]
#[serial]
async fn a_wrong_type_gets_the_envelope() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    for (method, uri, body) in SAMPLE {
        let got = send_raw(
            &state,
            method,
            uri,
            &token,
            Some("application/json"),
            body.to_string(),
        )
        .await;
        assert_envelope(uri, got, StatusCode::BAD_REQUEST, "invalid_request");
    }
}

#[tokio::test]
#[serial]
async fn a_body_with_no_json_content_type_gets_the_envelope() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    for (method, uri, _) in SAMPLE {
        let got = send_raw(&state, method, uri, &token, None, "{}".to_string()).await;
        assert_envelope(uri, got, StatusCode::BAD_REQUEST, "invalid_request");
    }
}

/// Puts the package limit back when the test ends, also on a failure.
struct DefaultLimit;

impl Drop for DefaultLimit {
    fn drop(&mut self) {
        crate::upload_limit::set_max_package_bytes(crate::upload_limit::DEFAULT_MAX_PACKAGE_BYTES)
            .expect("put back the default limit");
    }
}

#[tokio::test]
#[serial]
async fn a_body_over_the_limit_gets_the_envelope() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    // The smallest limit: the request body limit is then the multipart room.
    crate::upload_limit::set_max_package_bytes(1).expect("set a small limit");
    let _restore = DefaultLimit;
    let limit = crate::upload_limit::max_request_body_bytes();
    let big = format!(r#"{{"name": "{}"}}"#, "a".repeat(limit + 1));
    // The sample, and the key and pool routes, which read the body
    // themselves.
    let mut routes: Vec<(&str, &str)> = SAMPLE.iter().map(|(m, u, _)| (*m, *u)).collect();
    routes.push(("POST", "/v1/auth/keys"));
    routes.push(("PUT", "/v1/tenants/public/pools/t1240-none"));
    for (method, uri) in routes {
        let got = send_raw(
            &state,
            method,
            uri,
            &token,
            Some("application/json"),
            big.clone(),
        )
        .await;
        assert_envelope(uri, got, StatusCode::PAYLOAD_TOO_LARGE, "body_too_large");
    }
}
