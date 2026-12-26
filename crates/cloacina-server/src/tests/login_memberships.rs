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

//! CLOACINA-T-1598: one OIDC login holds a key for each tenant that it maps
//! to. `POST /v1/auth/memberships` gives the keys of the login again, for the
//! tenants that the allowlist gives now. Logout ends each key of the login.
//! These tests need Postgres, like the other router tests.

use super::oidc_group_changes::{MockIdp, current, make_due_for_a_check, with_map};
use super::*;
use cloacina_service_dal::ServiceDal;
use std::collections::HashMap;

/// A login that holds one key for each of `tenants` (`(tenant, role)`), as
/// the callback opens it: the rows share the login id and the claims.
struct Login {
    keys: HashMap<String, String>,
    login_id: uuid::Uuid,
    subject: String,
    deadline: chrono::DateTime<chrono::Utc>,
}

async fn open_login(state: &AppState, tenants: &[(&str, &str)], groups: &[&str]) -> Login {
    let subject = format!("sub-{}", uuid::Uuid::new_v4());
    let login_id = uuid::Uuid::new_v4();
    let deadline = chrono::Utc::now() + chrono::Duration::hours(8);
    let claims = serde_json::json!({
        "sub": subject,
        "email": null,
        "email_verified": null,
        "groups": groups,
    })
    .to_string();
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let mut keys = HashMap::new();
    for (tenant, role) in tenants {
        let principal = ResolvedPrincipal {
            tenant: Some(tenant.to_string()),
            role: role.to_string(),
            provenance: format!("oidc:{TEST_ISSUER}:{subject}"),
            max_priority: None,
        };
        let (plaintext, info) =
            mint_for_principal(state, &principal, std::time::Duration::from_secs(900))
                .await
                .expect("mint login key");
        dal.oidc_sessions()
            .create_login_session(info.id, TEST_ISSUER, deadline, login_id, &claims, None)
            .await
            .expect("open login session");
        keys.insert(tenant.to_string(), plaintext);
    }
    Login {
        keys,
        login_id,
        subject,
        deadline,
    }
}

fn post(uri: &str, token: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method("POST")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

/// Calls the route. Gives the status, the body, and the answer as
/// `tenant -> (key, role)`.
async fn memberships(
    state: &AppState,
    key: &str,
) -> (
    StatusCode,
    serde_json::Value,
    HashMap<String, (String, String)>,
) {
    let (status, body) = send_request(
        build_router(state.clone()),
        post("/v1/auth/memberships", key),
    )
    .await;
    let by_tenant = by_tenant(&body);
    (status, body, by_tenant)
}

fn by_tenant(body: &serde_json::Value) -> HashMap<String, (String, String)> {
    body.as_array()
        .map(|rows| {
            rows.iter()
                .map(|m| {
                    (
                        m["tenant"].as_str().unwrap_or_default().to_string(),
                        (
                            m["key"].as_str().unwrap_or_default().to_string(),
                            m["role"].as_str().unwrap_or_default().to_string(),
                        ),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn works(state: &AppState, key: &str) -> bool {
    crate::routes::auth::validate_token(state, key)
        .await
        .is_ok()
}

async fn rows_of(state: &AppState, login_id: uuid::Uuid) -> Vec<uuid::Uuid> {
    cloacina::dal::DAL::new(state.database.clone())
        .oidc_sessions()
        .login_key_ids(login_id)
        .await
        .expect("read the rows of the login")
}

const TWO_TENANTS: &str = "group:eng=public:write;group:eng=svc-billing:read";

/// One live key of the login gives a new key for each tenant of the login.
/// The old keys stop. The deadline of the login does not move.
#[tokio::test]
#[serial]
async fn one_key_gives_a_new_key_for_each_tenant_of_the_login() {
    let state = with_map(&test_state().await, TWO_TENANTS);
    let login = open_login(
        &state,
        &[("public", "write"), ("svc-billing", "read")],
        &["eng"],
    )
    .await;

    let (status, body, answer) = memberships(&state, &login.keys["public"]).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(answer.len(), 2, "body: {body}");
    assert_eq!(answer["public"].1, "write");
    assert_eq!(answer["svc-billing"].1, "read");

    for (tenant, (key, role)) in &answer {
        let auth = crate::routes::auth::validate_token(&state, key)
            .await
            .expect("the new key works");
        assert_eq!(auth.tenant_id.as_deref(), Some(tenant.as_str()));
        assert_eq!(&auth.permissions, role);
        assert!(!auth.is_admin);
        let row = cloacina::dal::DAL::new(state.database.clone())
            .oidc_sessions()
            .get_login_session(auth.key_id)
            .await
            .expect("read")
            .expect("the row of the tenant moved to the new key");
        assert_eq!(row.login_id, Some(login.login_id));
        let moved = (row.expires_at.expect("a deadline") - login.deadline)
            .num_milliseconds()
            .abs();
        assert!(moved < 1000, "the deadline moved by {moved} ms");
    }
    for (tenant, old) in &login.keys {
        assert!(
            !works(&state, old).await,
            "the old key of {tenant} still works"
        );
    }
    assert_eq!(rows_of(&state, login.login_id).await.len(), 2);
}

/// The allowlist maps a tenant after the sign-in: the answer has a key for
/// it, in the same login.
#[tokio::test]
#[serial]
async fn a_tenant_added_after_the_sign_in_gets_a_key() {
    let state = with_map(&test_state().await, "group:eng=public:write");
    let login = open_login(&state, &[("public", "write")], &["eng"]).await;

    let added = with_map(&state, TWO_TENANTS);
    let (status, body, answer) = memberships(&added, &login.keys["public"]).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(answer.len(), 2, "body: {body}");

    let auth = crate::routes::auth::validate_token(&state, &answer["svc-billing"].0)
        .await
        .expect("the key of the new tenant works");
    assert_eq!(auth.tenant_id.as_deref(), Some("svc-billing"));
    assert_eq!(auth.permissions, "read");
    let row = cloacina::dal::DAL::new(state.database.clone())
        .oidc_sessions()
        .get_login_session(auth.key_id)
        .await
        .expect("read")
        .expect("the new tenant has a row");
    assert_eq!(row.login_id, Some(login.login_id));
    let moved = (row.expires_at.expect("a deadline") - login.deadline)
        .num_milliseconds()
        .abs();
    assert!(
        moved < 1000,
        "the new row has another deadline ({moved} ms)"
    );
    assert!(row.claims.as_deref().unwrap().contains(&login.subject));

    // The new key is a key of the login: it gives the memberships too.
    let (status, body, again) = memberships(&added, &answer["svc-billing"].0).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(again.len(), 2, "body: {body}");
}

/// The allowlist no longer maps a tenant: the answer has no key for it, its
/// old key stops, and the server deletes its row. A lower role applies to the new key.
#[tokio::test]
#[serial]
async fn a_removed_tenant_gets_no_key_and_a_lower_role_applies() {
    let state = with_map(&test_state().await, TWO_TENANTS);
    let login = open_login(
        &state,
        &[("public", "write"), ("svc-billing", "read")],
        &["eng"],
    )
    .await;

    let removed = with_map(&state, "group:eng=public:read");
    let (status, body, answer) = memberships(&removed, &login.keys["public"]).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        answer.keys().collect::<Vec<_>>(),
        vec!["public"],
        "body: {body}"
    );
    assert_eq!(answer["public"].1, "read");
    assert!(!works(&state, &login.keys["svc-billing"]).await);
    assert_eq!(rows_of(&state, login.login_id).await.len(), 1);
}

/// The caller's own tenant is no longer mapped, and another tenant of the
/// login is: the answer has the other tenant only.
#[tokio::test]
#[serial]
async fn the_callers_own_tenant_can_be_the_one_removed() {
    let state = with_map(&test_state().await, TWO_TENANTS);
    let login = open_login(
        &state,
        &[("public", "write"), ("svc-billing", "read")],
        &["eng"],
    )
    .await;

    let removed = with_map(&state, "group:eng=svc-billing:read");
    let (status, body, answer) = memberships(&removed, &login.keys["public"]).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        answer.keys().collect::<Vec<_>>(),
        vec!["svc-billing"],
        "body: {body}"
    );
    assert!(!works(&state, &login.keys["public"]).await);
}

/// The allowlist maps no tenant of the login: the login ends.
#[tokio::test]
#[serial]
async fn a_login_that_maps_to_no_tenant_ends() {
    let state = with_map(&test_state().await, TWO_TENANTS);
    let login = open_login(
        &state,
        &[("public", "write"), ("svc-billing", "read")],
        &["eng"],
    )
    .await;

    let none = with_map(&state, "group:other=public:read");
    let (status, body, _) = memberships(&none, &login.keys["public"]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    for old in login.keys.values() {
        assert!(!works(&state, old).await);
    }
    assert!(rows_of(&state, login.login_id).await.is_empty());
}

/// A key that no OIDC login minted has no memberships to give.
#[tokio::test]
#[serial]
async fn a_key_of_no_oidc_login_is_refused() {
    let state = test_state().await;
    let principal = ResolvedPrincipal {
        tenant: Some("public".to_string()),
        role: "read".to_string(),
        provenance: format!("local:{}", uuid::Uuid::new_v4()),
        max_priority: None,
    };
    let (local, _) = mint_for_principal(&state, &principal, std::time::Duration::from_secs(900))
        .await
        .expect("mint");
    let (status, body, _) = memberships(&state, &local).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(body["code"], "not_refreshable", "body: {body}");
    assert!(works(&state, &local).await, "the key is not changed");

    // A session from before the login id: it has no claims to map again.
    let (old, _) = mint_oidc_session(
        &state,
        Some("public"),
        "write",
        std::time::Duration::from_secs(900),
        chrono::Utc::now() + chrono::Duration::hours(8),
    )
    .await;
    let (status, body, _) = memberships(&state, &old).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(body["code"], "not_refreshable", "body: {body}");
    assert!(works(&state, &old).await, "the key is not changed");
}

async fn memberships_with_idp(
    state: &AppState,
    key: &str,
    idp: &MockIdp,
) -> (StatusCode, serde_json::Value) {
    let auth = crate::routes::auth::validate_token(state, key)
        .await
        .expect("the key works");
    let response = crate::routes::session::memberships_with(
        state,
        auth,
        Some(idp as &dyn crate::oidc::IdpClaimsCheck),
    )
    .await;
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})),
    )
}

/// The group check is due: the route asks the IdP, and the answer follows
/// the groups that the IdP gives now.
#[tokio::test]
#[serial]
async fn the_route_checks_the_groups_at_the_idp_when_the_check_is_due() {
    let state = with_map(
        &test_state().await,
        "group:eng=public:write;group:billing=svc-billing:read",
    );
    let login = open_login(&state, &[("public", "write")], &["eng"]).await;
    make_due_for_a_check(&state, login.login_id).await;
    let idp = MockIdp::new(current(&login.subject, &["eng", "billing"], Some("rt-2")));

    let (status, body) = memberships_with_idp(&state, &login.keys["public"], &idp).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(idp.calls(), 1);
    let answer = by_tenant(&body);
    assert_eq!(answer.len(), 2, "body: {body}");
    assert_eq!(answer["svc-billing"].1, "read");

    // The check was just done, and the new row has the time of it: a call
    // with the key of the new row does not ask the IdP.
    let idp2 = MockIdp::new(current(&login.subject, &[], None));
    let (status, body) = memberships_with_idp(&state, &answer["svc-billing"].0, &idp2).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(idp2.calls(), 0);
    assert_eq!(by_tenant(&body).len(), 2, "body: {body}");
}

/// The IdP refuses the refresh token: each key of the login stops.
#[tokio::test]
#[serial]
async fn a_refused_refresh_token_ends_each_key_of_the_login() {
    let state = with_map(&test_state().await, TWO_TENANTS);
    let login = open_login(
        &state,
        &[("public", "write"), ("svc-billing", "read")],
        &["eng"],
    )
    .await;
    make_due_for_a_check(&state, login.login_id).await;
    let idp = MockIdp::new(crate::oidc::ClaimsCheck::Refused("invalid_grant".into()));

    let (status, body) = memberships_with_idp(&state, &login.keys["svc-billing"], &idp).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    for old in login.keys.values() {
        assert!(!works(&state, old).await);
    }
    assert!(rows_of(&state, login.login_id).await.is_empty());
}

/// Logout with one key of a login ends each key of that login, and no key of
/// another login.
#[tokio::test]
#[serial]
async fn logout_ends_each_key_of_the_login() {
    let state = with_map(&test_state().await, TWO_TENANTS);
    let login = open_login(
        &state,
        &[("public", "write"), ("svc-billing", "read")],
        &["eng"],
    )
    .await;
    let other = open_login(&state, &[("public", "write")], &["eng"]).await;

    let (status, body) = send_request(
        build_router(state.clone()),
        post("/v1/auth/logout", &login.keys["public"]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    for (tenant, key) in &login.keys {
        assert!(!works(&state, key).await, "the key of {tenant} still works");
    }
    assert!(rows_of(&state, login.login_id).await.is_empty());
    assert!(
        works(&state, &other.keys["public"]).await,
        "the key of another login is not changed"
    );
    assert_eq!(rows_of(&state, other.login_id).await.len(), 1);
}

/// The audit record has one logout row for each tenant of the login, each
/// with the key of that tenant.
#[tokio::test]
#[serial]
async fn logout_writes_an_audit_row_for_each_tenant_of_the_login() {
    let state = with_map(&test_state().await, TWO_TENANTS);
    let login = open_login(
        &state,
        &[("public", "write"), ("svc-billing", "read")],
        &["eng"],
    )
    .await;
    let mut key_ids = HashMap::new();
    for (tenant, key) in &login.keys {
        let auth = crate::routes::auth::validate_token(&state, key)
            .await
            .expect("the key works");
        key_ids.insert(tenant.clone(), auth.key_id.to_string());
    }

    let (status, body) = send_request(
        build_router(state.clone()),
        post("/v1/auth/logout", &login.keys["public"]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    let rows = logout_rows(&state, key_ids.values().cloned().collect()).await;
    for (tenant, key_id) in &key_ids {
        assert!(
            rows.iter().any(|(row_key, row_tenant)| row_key == key_id
                && row_tenant.as_deref() == Some(tenant.as_str())),
            "no logout row for the key of {tenant}: {rows:?}"
        );
    }
    assert_eq!(rows.len(), 2, "{rows:?}");
}

/// A tenant that the login enters after the sign-in gets an `auth.login` row
/// with its new key. A call that only replaces keys writes no row.
#[tokio::test]
#[serial]
async fn a_tenant_added_after_the_sign_in_gets_a_login_audit_row() {
    let state = with_map(&test_state().await, "group:eng=public:write");
    let login = open_login(&state, &[("public", "write")], &["eng"]).await;

    // The key ids of each key that the two calls minted. The second call
    // revokes the keys of the first, so read their ids before it.
    let added = with_map(&state, TWO_TENANTS);
    let mut key_ids = HashMap::new();
    let mut key = login.keys["public"].clone();
    for name in ["first", "second"] {
        let (status, body, answer) = memberships(&added, &key).await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        assert_eq!(answer.len(), 2, "body: {body}");
        for (tenant, (minted, _)) in &answer {
            let auth = crate::routes::auth::validate_token(&state, minted)
                .await
                .expect("the new key works");
            key_ids.insert(format!("{name}/{tenant}"), auth.key_id.to_string());
        }
        key = answer["public"].0.clone();
    }
    let rows = audit_rows(&state, "auth.login", key_ids.values().cloned().collect()).await;
    assert_eq!(
        rows,
        vec![(
            key_ids["first/svc-billing"].clone(),
            Some("svc-billing".to_string())
        )],
        "only the tenant that the login entered has a row"
    );
}

/// The `auth.logout` rows of `key_ids`: `(actor key id, tenant)`.
async fn logout_rows(state: &AppState, key_ids: Vec<String>) -> Vec<(String, Option<String>)> {
    audit_rows(state, "auth.logout", key_ids).await
}

/// The audit rows of `action` whose actor is one of `key_ids`: `(actor key
/// id, tenant)`.
async fn audit_rows(
    state: &AppState,
    action: &'static str,
    key_ids: Vec<String>,
) -> Vec<(String, Option<String>)> {
    use diesel::RunQueryDsl;
    #[derive(diesel::QueryableByName)]
    struct Row {
        #[diesel(sql_type = diesel::sql_types::Text)]
        actor_key_id: String,
        #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
        tenant_id: Option<String>,
    }
    let conn = state
        .database
        .get_postgres_connection()
        .await
        .expect("connection");
    let rows: Vec<Row> = conn
        .interact(move |conn| {
            diesel::sql_query(
                "SELECT actor_key_id::text AS actor_key_id, tenant_id::text AS tenant_id \
                 FROM audit_events WHERE action = $2 AND actor_key_id::text = ANY($1)",
            )
            .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(key_ids)
            .bind::<diesel::sql_types::Text, _>(action)
            .load(conn)
        })
        .await
        .expect("interact")
        .expect("read the audit rows");
    rows.into_iter()
        .map(|r| (r.actor_key_id, r.tenant_id))
        .collect()
}
