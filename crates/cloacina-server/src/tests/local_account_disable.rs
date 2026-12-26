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

//! CLOACINA-T-1423: when an admin disables a local account, the keys of its
//! logins fail at once. They fail on the server that disabled it, and on
//! another server that had them in its key cache. The keys of another account
//! stay valid. These tests need Postgres, like the other router tests.

use super::*;
use cloacina_service_dal::ServiceDal;

/// A second server state. The revocation notice clears its key cache.
/// Keep the returned sender alive for the test: dropping it stops the listener.
async fn other_server() -> (AppState, tokio::sync::watch::Sender<bool>) {
    let other = test_state().await;
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    crate::routes::auth::spawn_key_revocation_listener(
        TEST_DB_URL.to_string(),
        other.key_cache.clone(),
        stop_rx,
    );
    // Let the listener connect: its first wake clears the cache once.
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    (other, stop)
}

/// True when `server` refuses `key` within 5 s.
async fn refused_within_5s(server: &AppState, key: &str) -> bool {
    let started = std::time::Instant::now();
    loop {
        if crate::routes::auth::validate_token(server, key)
            .await
            .is_err()
        {
            return true;
        }
        if started.elapsed() > std::time::Duration::from_secs(5) {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// A local account of the tenant `public` with a unique username (the test
/// database persists across runs), and the key of one login of it.
async fn account_and_login(state: &AppState) -> (uuid::Uuid, String) {
    let username = format!("t1423-{}", uuid::Uuid::new_v4().simple());
    let password = "correct-horse-battery-staple";
    let account = cloacina::dal::DAL::new(state.database.clone())
        .local_accounts()
        .create(&username, password, Some("public"), "read")
        .await
        .expect("create local account");
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/auth/local/login")
        .header("Content-Type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "username": username,
                "password": password,
                "tenant": "public",
            })
            .to_string(),
        ))
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), request).await;
    assert_eq!(status, StatusCode::OK, "login: {body:?}");
    let key = body["key"].as_str().expect("a login key").to_string();
    (account.id, key)
}

#[tokio::test]
#[serial]
async fn a_disabled_accounts_keys_are_refused_on_each_server() {
    let (other, _stop) = other_server().await;
    let state = test_state().await;
    let admin = create_test_api_key(&state).await;

    let (disabled_id, disabled_key) = account_and_login(&state).await;
    let (_kept_id, kept_key) = account_and_login(&state).await;
    // Both servers take and cache both keys.
    for server in [&state, &other] {
        for key in [&disabled_key, &kept_key] {
            crate::routes::auth::validate_token(server, key)
                .await
                .expect("the key works before the disable");
        }
    }

    let request = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/public/accounts/{disabled_id}"))
        .header("Authorization", format!("Bearer {admin}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), request).await;
    assert_eq!(status, StatusCode::OK, "disable: {body:?}");

    assert!(
        crate::routes::auth::validate_token(&state, &disabled_key)
            .await
            .is_err(),
        "the server that disabled the account still takes its key"
    );
    assert!(
        refused_within_5s(&other, &disabled_key).await,
        "the other server still takes the key 5 s after the disable"
    );

    // The refresh of the disabled account's session is refused.
    let (status, body) =
        send_request(build_router(state.clone()), refresh_request(&disabled_key)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "refresh: {body:?}");

    // The other account's key stays valid on both servers.
    for server in [&state, &other] {
        crate::routes::auth::validate_token(server, &kept_key)
            .await
            .expect("the key of another account stays valid");
    }

    // Enabling the account again does not bring the old key back.
    cloacina::dal::DAL::new(state.database.clone())
        .local_accounts()
        .set_status(disabled_id, "public", "active")
        .await
        .expect("enable the account");
    assert!(
        crate::routes::auth::validate_token(&state, &disabled_key)
            .await
            .is_err(),
        "the old key works again after the account is enabled"
    );
}
