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

//! CLOACINA-T-1559: the refresh of a local login key, and the refresh of a
//! key that no login minted. These tests need Postgres, like the other
//! router tests.

use super::*;
use crate::identity::{ResolvedPrincipal, mint_for_principal};
use cloacina_service_dal::ServiceDal;

/// Mints a key with the provenance `provenance`, as a login does. Gives
/// `(plaintext_key, key_id)`.
async fn mint(state: &AppState, provenance: String) -> (String, uuid::Uuid) {
    let principal = ResolvedPrincipal {
        tenant: Some("public".to_string()),
        role: "read".to_string(),
        provenance,
        max_priority: None,
    };
    let (plaintext, info) =
        mint_for_principal(state, &principal, std::time::Duration::from_secs(900))
            .await
            .expect("mint a login key");
    (plaintext, info.id)
}

async fn local_account(state: &AppState) -> uuid::Uuid {
    let username = format!("t1559-{}", uuid::Uuid::new_v4().simple());
    cloacina::dal::DAL::new(state.database.clone())
        .local_accounts()
        .create(
            &username,
            "correct-horse-battery-staple",
            Some("public"),
            "read",
        )
        .await
        .expect("create local account")
        .id
}

async fn is_revoked(state: &AppState, key_id: uuid::Uuid) -> bool {
    cloacina::dal::DAL::new(state.database.clone())
        .api_keys()
        .get_key(key_id)
        .await
        .expect("get key")
        .is_none_or(|info| info.revoked)
}

/// A local login key refreshes to a new key of the same scope, and the
/// refresh revokes the old key.
#[tokio::test]
#[serial]
async fn a_local_login_key_refreshes_and_the_old_key_is_revoked() {
    let state = test_state().await;
    let account = local_account(&state).await;
    let (key, key_id) = mint(&state, format!("local:{account}")).await;

    let (status, body) = send_request(build_router(state.clone()), refresh_request(&key)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["tenant_id"], "public", "body: {body}");
    assert_eq!(body["role"], "read", "body: {body}");
    assert!(
        body["key"].as_str().is_some_and(|k| k != key),
        "body: {body}"
    );
    assert!(body["expires_at"].is_string(), "body: {body}");
    assert!(is_revoked(&state, key_id).await, "the old key still works");
}

/// The refresh refuses and revokes the key of a local account that is no
/// longer active.
#[tokio::test]
#[serial]
async fn a_local_key_of_a_disabled_account_is_refused_and_revoked() {
    let state = test_state().await;
    let account = local_account(&state).await;
    let (key, key_id) = mint(&state, format!("local:{account}")).await;
    cloacina::dal::DAL::new(state.database.clone())
        .local_accounts()
        .set_status(account, "public", "disabled")
        .await
        .expect("disable the account");

    let (status, body) = send_request(build_router(state.clone()), refresh_request(&key)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert!(
        body.to_string().contains("account is no longer active"),
        "body: {body}"
    );
    assert!(is_revoked(&state, key_id).await, "the key still works");
}

/// A key that no login minted is not refreshable.
#[tokio::test]
#[serial]
async fn a_key_that_no_login_minted_is_not_refreshable() {
    let state = test_state().await;
    let key = create_test_api_key(&state).await;
    let (status, body) = send_request(build_router(state.clone()), refresh_request(&key)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(body.to_string().contains("not_refreshable"), "body: {body}");
}

/// The key of a login provider that the server cannot refresh gets 501.
#[tokio::test]
#[serial]
async fn a_key_of_an_unknown_provider_is_refused_as_unsupported() {
    let state = test_state().await;
    let (key, key_id) = mint(&state, "saml:idp.example.org:robin".to_string()).await;
    let (status, body) = send_request(build_router(state.clone()), refresh_request(&key)).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "body: {body}");
    assert!(
        body.to_string().contains("refresh_unsupported"),
        "body: {body}"
    );
    assert!(!is_revoked(&state, key_id).await, "the key was revoked");
}
