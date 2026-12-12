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

//! The members of the tenants file as OIDC allowlist rules
//! (CLOACINA-T-1521). They need Postgres, like the other tests of this
//! crate.
//!
//! - A read of the file installs one `email:` rule per member, next to the
//!   rules of the map. A new file replaces them. A file that is not valid
//!   keeps them.
//! - A restart with the file applied already installs them.
//! - A person in two tenants gets two memberships.
//! - The next refresh refuses a person taken out of the file.

use super::*;

use crate::identity::{ResolvedPrincipal, mint_for_principal};
use crate::oidc::{ClaimMatch, IdentityClaims, MappingPolicy, MappingRule};
use crate::tenants_file::watch::{Watch, read_and_apply};

const ISSUER: &str = "https://idp.test/realms/t1521";

/// A tenant name of this test, held by `cleanup`.
fn tenant(cleanup: &Cleanup, label: &str) -> String {
    cleanup.tenant(&format!(
        "t1521_{label}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ))
}

/// A tenants file with `tenants` (YAML, indented by two spaces).
fn file(tenants: &str) -> String {
    format!("apiVersion: cloacina.io/v1\nkind: Tenants\nallow_empty: true\ntenants:\n{tenants}")
}

/// A state whose allowlist has the map `map` and no file rules: the state
/// of a server that just started.
fn with_map(state: &AppState, map: &str) -> AppState {
    let mut state = state.clone();
    state.oidc_policy = Arc::new(MappingPolicy::parse(map));
    state
}

/// Write `text` to `path` and read it the way the watch does.
async fn read(state: &AppState, path: &std::path::Path, watch: &mut Watch, text: &str) {
    std::fs::write(path, text).expect("write the file");
    read_and_apply(state, path, watch).await.expect("read");
}

fn email(email: &str) -> IdentityClaims {
    IdentityClaims {
        subject: format!("sub-{email}"),
        email: Some(email.to_string()),
        email_verified: Some(true),
        groups: vec![],
    }
}

/// The `(tenant, role)` of each membership of `claims`, sorted.
fn memberships(state: &AppState, claims: &IdentityClaims) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = state
        .oidc_policy
        .resolve_all(claims, ISSUER)
        .into_iter()
        .map(|p| (p.tenant.unwrap_or_else(|| "_".into()), p.role))
        .collect();
    out.sort();
    out
}

/// Undeclare `tenant` and delete it through the API: the API refuses to
/// delete a declared tenant (CLOACINA-T-1516).
async fn delete_tenant(state: &AppState, token: &str, tenant: &str) {
    cloacina::dal::DAL::new(state.database.clone())
        .tenant_declarations()
        .undeclare(tenant, None)
        .await
        .expect("undeclare");
    let request = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/{tenant}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), request).await;
    assert_eq!(status, StatusCode::OK, "delete {tenant}: {body:?}");
}

/// A read installs the member rules next to the map. A new file replaces
/// them, and a file that is not valid keeps them. A tenant taken out of the
/// file takes the rules of its members with it.
#[tokio::test]
#[serial]
async fn a_read_installs_member_rules_and_a_new_file_replaces_them() {
    let base = test_state().await;
    let token = create_test_api_key(&base).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "rules_a");
    let b = tenant(&cleanup, "rules_b");
    let state = with_map(&base, &format!("domain:example.org={a}:read"));
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tenants.yaml");
    let mut watch = Watch::default();

    read(
        &state,
        &path,
        &mut watch,
        &file(&format!(
            "  - name: {a}\n    members:\n      - email: Robin@Example.org\n        role: admin\n        \
             max_priority: 2\n      - email: sam@example.org\n        role: write\n  \
             - name: {b}\n    members:\n      - email: robin@example.org\n        role: read\n"
        )),
    )
    .await;
    let rules = state.oidc_policy.file_rules();
    assert_eq!(
        rules.as_ref(),
        &vec![
            MappingRule {
                claim: ClaimMatch::Email("Robin@Example.org".into()),
                tenant: Some(a.clone()),
                role: "admin".into(),
                max_priority: Some(2),
            },
            MappingRule {
                claim: ClaimMatch::Email("sam@example.org".into()),
                tenant: Some(a.clone()),
                role: "write".into(),
                max_priority: None,
            },
            MappingRule {
                claim: ClaimMatch::Email("robin@example.org".into()),
                tenant: Some(b.clone()),
                role: "read".into(),
                max_priority: None,
            },
        ]
    );
    // The map stays, after the file rules.
    assert_eq!(state.oidc_policy.rules().len(), 1);
    assert_eq!(
        memberships(&state, &email("jamie@example.org")),
        vec![(a.clone(), "read".into())]
    );
    // A person in two tenants gets both; the file's role wins over the map.
    assert_eq!(
        memberships(&state, &email("robin@example.org")),
        vec![(a.clone(), "admin".into()), (b.clone(), "read".into())]
    );

    // A new file replaces the rules: Sam leaves, Robin leaves tenant a.
    read(
        &state,
        &path,
        &mut watch,
        &file(&format!(
            "  - name: {a}\n  - name: {b}\n    members:\n      - email: robin@example.org\n        \
             role: write\n"
        )),
    )
    .await;
    assert_eq!(state.oidc_policy.file_rules().len(), 1);
    assert_eq!(
        memberships(&state, &email("robin@example.org")),
        vec![(a.clone(), "read".into()), (b.clone(), "write".into())]
    );
    assert_eq!(
        memberships(&state, &email("sam@example.org")),
        vec![(a.clone(), "read".into())]
    );

    // A file that is not valid keeps the last rules.
    read(
        &state,
        &path,
        &mut watch,
        &file(&format!(
            "  - name: {a}\n    members:\n      - email: not-an-email\n        role: admin\n"
        )),
    )
    .await;
    assert_eq!(state.oidc_policy.file_rules().len(), 1);

    // Tenant b taken out of the file: its members' rules go with it.
    read(
        &state,
        &path,
        &mut watch,
        &file(&format!("  - name: {a}\n")),
    )
    .await;
    assert!(state.oidc_policy.file_rules().is_empty());
    assert_eq!(
        memberships(&state, &email("robin@example.org")),
        vec![(a.clone(), "read".into())]
    );

    delete_tenant(&base, &token, &a).await;
    delete_tenant(&base, &token, &b).await;
}

/// A restart: the database has the file applied, so the pass does nothing,
/// and the new server still installs the member rules.
#[tokio::test]
#[serial]
async fn a_restart_with_the_file_applied_installs_the_member_rules() {
    let base = test_state().await;
    let token = create_test_api_key(&base).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "restart");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tenants.yaml");
    let text = file(&format!(
        "  - name: {a}\n    members:\n      - email: robin@example.org\n        role: write\n"
    ));

    let first = with_map(&base, "");
    read(&first, &path, &mut Watch::default(), &text).await;
    assert_eq!(first.oidc_policy.file_rules().len(), 1);

    let restarted = with_map(&base, "");
    assert!(restarted.oidc_policy.file_rules().is_empty());
    std::fs::write(&path, &text).expect("write");
    let outcome = read_and_apply(&restarted, &path, &mut Watch::default())
        .await
        .expect("read");
    assert_eq!(
        outcome,
        Some(crate::tenants_file::reconcile::Outcome::Unchanged)
    );
    assert_eq!(
        memberships(&restarted, &email("robin@example.org")),
        vec![(a.clone(), "write".into())]
    );

    delete_tenant(&base, &token, &a).await;
}

/// A login session of `tenant` for `claims`, opened as the callback opens
/// it. Returns the key.
async fn open_login_session(
    state: &AppState,
    tenant: &str,
    role: &str,
    claims: &IdentityClaims,
) -> String {
    let principal = ResolvedPrincipal {
        tenant: Some(tenant.to_string()),
        role: role.to_string(),
        provenance: format!("oidc:{ISSUER}:{}", claims.subject),
        max_priority: None,
    };
    let (plaintext, info) =
        mint_for_principal(state, &principal, std::time::Duration::from_secs(900))
            .await
            .expect("mint login key");
    cloacina::dal::DAL::new(state.database.clone())
        .oidc_sessions()
        .create_login_session(
            info.id,
            ISSUER,
            chrono::Utc::now() + chrono::Duration::hours(8),
            uuid::Uuid::new_v4(),
            &serde_json::to_string(claims).expect("claims"),
            None,
        )
        .await
        .expect("open login session");
    plaintext
}

fn refresh_request(token: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method("POST")
        .uri("/v1/auth/refresh")
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

/// The next refresh refuses a person taken out of the file, and the server
/// revokes the key. A change of role applies at the refresh before that.
#[tokio::test]
#[serial]
async fn a_member_taken_out_of_the_file_is_refused_at_the_next_refresh() {
    let base = test_state().await;
    let token = create_test_api_key(&base).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "refresh");
    let state = with_map(&base, "");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tenants.yaml");
    let mut watch = Watch::default();
    let robin = email("ROBIN@example.org");

    read(
        &state,
        &path,
        &mut watch,
        &file(&format!(
            "  - name: {a}\n    members:\n      - email: robin@example.org\n        role: write\n"
        )),
    )
    .await;
    let principals = state.oidc_policy.resolve_all(&robin, ISSUER);
    assert_eq!(principals.len(), 1, "{principals:?}");
    let key = open_login_session(&state, &a, "write", &robin).await;

    // A lower role in the file: the refresh gives it.
    read(
        &state,
        &path,
        &mut watch,
        &file(&format!(
            "  - name: {a}\n    members:\n      - email: robin@example.org\n        role: read\n"
        )),
    )
    .await;
    let (status, body) = send_request(build_router(state.clone()), refresh_request(&key)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["role"], "read", "body: {body}");
    let key = body["key"].as_str().expect("a key").to_string();

    // Robin taken out of the file: the next refresh is refused.
    read(
        &state,
        &path,
        &mut watch,
        &file(&format!("  - name: {a}\n")),
    )
    .await;
    let (status, body) = send_request(build_router(state.clone()), refresh_request(&key)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert!(
        crate::routes::auth::validate_token(&state, &key)
            .await
            .is_err(),
        "the key of an ended session is revoked"
    );

    delete_tenant(&base, &token, &a).await;
}
