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

//! The lifecycle of a login session: `/auth/refresh`, `/auth/memberships` and
//! `/auth/logout` (CLOACINA-T-0794, CLOACINA-T-1598).
//!
//! The routes need **authentication**: the caller sends its current key.
//! `refresh` makes a new key with a short TTL before the current key expires.
//! `memberships` does that for each tenant of an OIDC login in one call.
//! `logout` revokes each key of the login and removes the refresh state on
//! the server.
//!
//! The `issued_via` origin of the key selects the provider:
//! - `local:<account_id>`: a refresh checks that the account is still `active`
//!   (no external call; the local-accounts strand, CLOACINA-T-0795/0796).
//! - `oidc:<issuer>:<sub>`: a refresh makes a new key in the login session on
//!   the server that the callback opened (CLOACINA-T-0923; before that, 501).
//!
//! # The OIDC session (CLOACINA-T-0923, CLOACINA-T-1082)
//!
//! The callback opens one `oidc_sessions` row for each tenant that the login
//! maps to. The `expires_at` of the row is the **absolute** deadline of the
//! session (`CLOACINA_OIDC_SESSION_MAX_AGE_S`, default 8h). A refresh makes a
//! new 15-minute key in that window, moves the session to it, and revokes the
//! old key.
//!
//! The rows of a login hold its claims. Each refresh runs the **current**
//! allowlist on them. A lower role applies to the new key. When the allowlist
//! no longer maps a tenant, the row of that tenant ends.
//!
//! One person can be a member of some tenants (CLOACINA-A-0027): a tenant is
//! a team, or a service whose workflows one service defines. A key reaches
//! one tenant, so the login holds one key for each. A browser keeps only one
//! of them fresh.
//!
//! `memberships` takes any live key of the login. It gives a new key for each
//! tenant that the allowlist maps the identity to **now**. A tenant added
//! after the sign-in gets a row, and the row of a removed tenant ends. No
//! deadline moves.
//!
//! The server reads the map at start. Thus a map change needs a rolling restart. The live sessions
//! then follow at their next refresh.
//!
//! A refresh does not always call the IdP. When the login gave a refresh token
//! (and the server has a KEK), the rows store it, bound to the login. Once per
//! `CLOACINA_OIDC_GROUP_CHECK_INTERVAL_S` (default 1h), one refresh of the login
//! uses it and reads the groups again. When the IdP refuses the token, the
//! login ends. When the server cannot reach the IdP, the session keeps its last
//! claims until its deadline, with a warning. Rows from before CLOACINA-T-1082
//! have no claims, and keep their role until their deadline.
//!
//! # Scope
//!
//! The tenant comes from the **stored key row**. The role comes from the stored
//! key row (local, and OIDC rows with no claims) or from the current allowlist.
//! It never comes from data that the caller sends. `mint_for_principal` has
//! no `is_admin` parameter. Thus a refreshed key can never get the platform
//! admin flag, whatever the request.

use std::time::Duration;

use axum::{Extension, Json, extract::State, http::StatusCode, response::IntoResponse};
use serde::Serialize;
use tracing::{info, warn};
use utoipa::ToSchema;

use crate::AppState;
use crate::identity::{DEFAULT_MINTED_KEY_TTL, ResolvedPrincipal, mint_for_principal};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::local_auth::LocalLoginResponse;
use crate::routes::oidc_auth::OidcMembership;
use cloacina_service_dal::ServiceDal;

/// The default absolute lifetime of an OIDC login session. After it, refresh
/// stops working, and the user must sign in through the IdP again.
pub const DEFAULT_OIDC_SESSION_MAX_AGE: Duration = Duration::from_secs(8 * 60 * 60);

/// The absolute lifetime of an OIDC session, from
/// `CLOACINA_OIDC_SESSION_MAX_AGE_S`.
///
/// This setting controls the one cost of the session-record design: how long
/// the server can miss a deactivation at the IdP. Lower it (for example to
/// 3600) when the IdP decides who works for the company, and offboarding must take
/// effect in the same hour. Raise it for long kiosk sessions.
pub fn oidc_session_max_age() -> Duration {
    std::env::var("CLOACINA_OIDC_SESSION_MAX_AGE_S")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_OIDC_SESSION_MAX_AGE)
}

/// Default interval of the IdP group check of an OIDC login (CLOACINA-T-1082).
pub const DEFAULT_OIDC_GROUP_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// How often a refresh reads the groups again at the IdP, from
/// `CLOACINA_OIDC_GROUP_CHECK_INTERVAL_S`.
pub fn oidc_group_check_interval() -> Duration {
    std::env::var("CLOACINA_OIDC_GROUP_CHECK_INTERVAL_S")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_OIDC_GROUP_CHECK_INTERVAL)
}

/// Seals an IdP refresh token for the rows of `login_id` with the server KEK
/// (`CLOACINA_SECRET_KEK`), bound to the login. `None` when there is no token,
/// no KEK, or an encryption error. The server then reads the groups at login
/// only. The function never logs the token.
pub(crate) fn seal_refresh_token(token: Option<&str>, login_id: uuid::Uuid) -> Option<Vec<u8>> {
    use cloacina_service_dal::oidc_sessions::{encrypt_token_bound, refresh_token_aad};
    let token = token?;
    let kek = match cloacina::security::SecretStoreResolver::kek_from_env() {
        Ok(kek) => kek,
        Err(_) => {
            warn!(
                "oidc: the IdP gave a refresh token but CLOACINA_SECRET_KEK is not set: it is not \
                 stored, and this login's groups are read at login only"
            );
            return None;
        }
    };
    match encrypt_token_bound(
        token.as_bytes(),
        &kek,
        refresh_token_aad(login_id).as_bytes(),
    ) {
        Ok(sealed) => Some(sealed),
        Err(e) => {
            warn!("oidc: the IdP refresh token could not be encrypted, so it is not stored: {e}");
            None
        }
    }
}

fn open_refresh_token(sealed: &[u8], login_id: uuid::Uuid) -> Result<String, String> {
    use cloacina_service_dal::oidc_sessions::{decrypt_token_bound, refresh_token_aad};
    let kek = cloacina::security::SecretStoreResolver::kek_from_env().map_err(|e| e.to_string())?;
    let plain = decrypt_token_bound(sealed, &kek, refresh_token_aad(login_id).as_bytes())
        .map_err(|e| e.to_string())?;
    String::from_utf8(plain).map_err(|e| e.to_string())
}

/// What a refresh of an OIDC session does (CLOACINA-T-1082).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OidcScope {
    /// Make the new key with this role and the highest priority that it can set
    /// (CLOACINA-T-1123; `None` is the default of the role).
    Role(String, Option<u8>),
    /// End this row: the allowlist no longer maps the tenant.
    EndRow(&'static str),
    /// End each row of the login: the IdP ended it.
    EndLogin(&'static str),
}

/// The claims of a login now (CLOACINA-T-1082, CLOACINA-T-1598).
#[derive(Debug)]
pub(crate) enum LoginClaims {
    /// The claims to run the allowlist on.
    Current(crate::oidc::IdentityClaims),
    /// The row is from before CLOACINA-T-1082: it has no claims.
    NotStored,
    /// The server cannot read the stored claims.
    Unreadable,
    /// The IdP ended the login.
    Ended(&'static str),
}

/// The claims of the login of `session`: the stored claims, after the hourly
/// group check at the IdP when that check is due (CLOACINA-T-1082). A refresh
/// and the memberships route both start here, so the rows of one login have
/// one check and one set of claims.
// Cognitive complexity 49 (limit 25), 7 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn login_claims_now(
    state: &AppState,
    checker: Option<&dyn crate::oidc::IdpClaimsCheck>,
    session: &cloacina_service_dal::oidc_sessions::LoginSession,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<LoginClaims, ApiError> {
    use crate::oidc::{ClaimsCheck, IdentityClaims};

    let Some(raw) = session.claims.as_deref() else {
        return Ok(LoginClaims::NotStored);
    };
    let mut claims: IdentityClaims = match serde_json::from_str(raw) {
        Ok(c) => c,
        Err(e) => {
            warn!(login_id = ?session.login_id, "oidc refresh: the stored login claims cannot be read: {e}");
            return Ok(LoginClaims::Unreadable);
        }
    };

    if let (Some(login_id), Some(sealed), Some(checker)) =
        (session.login_id, session.refresh_enc.as_deref(), checker)
    {
        let interval = chrono::Duration::from_std(oidc_group_check_interval())
            .unwrap_or_else(|_| chrono::Duration::hours(1));
        let due = session.checked_at.is_none_or(|t| now - t >= interval);
        let dal = cloacina::dal::DAL::new(state.database.clone());
        let taken = due
            && dal
                .oidc_sessions()
                .claim_group_check(login_id, session.checked_at, now)
                .await
                .map_err(|e| ApiError::internal_logged("refresh failed", &e))?;
        if taken {
            match open_refresh_token(sealed, login_id) {
                Err(e) => warn!(
                    login_id = %login_id,
                    "oidc refresh: the stored IdP refresh token cannot be decrypted, so the \
                     groups are not checked at the IdP: {e}"
                ),
                Ok(token) => match checker.check(&token).await {
                    ClaimsCheck::Current {
                        claims: fresh,
                        refresh_token,
                    } => {
                        if fresh.subject != claims.subject {
                            warn!(login_id = %login_id, "oidc refresh: the IdP answered for another subject");
                            return Ok(LoginClaims::Ended(
                                "the identity provider answered for another identity — sign in again",
                            ));
                        }
                        claims = fresh;
                        let stored = serde_json::to_string(&claims).unwrap_or_default();
                        let resealed = seal_refresh_token(refresh_token.as_deref(), login_id);
                        dal.oidc_sessions()
                            .store_login_claims(login_id, &stored, resealed)
                            .await
                            .map_err(|e| ApiError::internal_logged("refresh failed", &e))?;
                        info!(login_id = %login_id, "oidc refresh: groups checked at the IdP");
                    }
                    ClaimsCheck::Refused(reason) => {
                        info!(login_id = %login_id, "oidc refresh: the IdP refused the refresh token: {reason}");
                        return Ok(LoginClaims::Ended(
                            "the identity provider ended the login — sign in again",
                        ));
                    }
                    ClaimsCheck::Unreachable(reason) => warn!(
                        login_id = %login_id,
                        "oidc refresh: the IdP could not be reached for the group check; the \
                         session keeps its last groups until its deadline: {reason}"
                    ),
                },
            }
        }
    }
    Ok(LoginClaims::Current(claims))
}

/// The role of the next key of an OIDC session row. It is the current
/// allowlist on the claims of the login ([`login_claims_now`]). A row with no
/// claims keeps the role of its key.
pub(crate) async fn oidc_scope_at_refresh(
    state: &AppState,
    checker: Option<&dyn crate::oidc::IdpClaimsCheck>,
    session: &cloacina_service_dal::oidc_sessions::LoginSession,
    key: &cloacina_service_dal::api_keys::ApiKeyInfo,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<OidcScope, ApiError> {
    let claims = match login_claims_now(state, checker, session, now).await? {
        LoginClaims::Current(claims) => claims,
        // Opened before CLOACINA-T-1082: the role of the key, to the deadline.
        LoginClaims::NotStored => {
            return Ok(OidcScope::Role(key.permissions.clone(), key.max_priority));
        }
        LoginClaims::Unreadable => {
            return Ok(OidcScope::EndRow(
                "the login session cannot be read — sign in again",
            ));
        }
        LoginClaims::Ended(reason) => return Ok(OidcScope::EndLogin(reason)),
    };
    let principals = state.oidc_policy.resolve_all(&claims, &session.provider);
    match principals.into_iter().find(|p| p.tenant == key.tenant_id) {
        Some(p) => Ok(OidcScope::Role(p.role, p.max_priority)),
        None => Ok(OidcScope::EndRow(
            "your identity is no longer mapped to this tenant — sign in again",
        )),
    }
}

/// Ends a login: deletes each row of `login_id` and the row of `key_id`,
/// revokes their keys and tells the other servers. Gives the keys that it
/// revoked, the key of the caller first. With no `login_id` (a local account,
/// a pasted key, a session from before CLOACINA-T-1082) it ends `key_id` only.
async fn end_login(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    key_id: uuid::Uuid,
    login_id: Option<uuid::Uuid>,
) -> Vec<uuid::Uuid> {
    let mut keys = vec![key_id];
    if let Some(login_id) = login_id {
        for key in dal
            .oidc_sessions()
            .delete_login(login_id)
            .await
            .unwrap_or_default()
        {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    let _ = dal.oidc_sessions().delete(key_id).await;
    for key in &keys {
        let _ = dal.api_keys().revoke_key(*key).await;
    }
    crate::routes::auth::announce_key_revocation_or_warn(state).await;
    keys
}

/// The answer of `POST /v1/auth/logout`.
#[derive(Debug, Serialize, ToSchema)]
pub struct LogoutResponse {
    /// The outcome of the logout: `logged_out`.
    pub status: String,
}

/// The caller's own identity and role. With it, the UI shows the write and
/// admin controls only to a key with that role. Thus it does not offer actions
/// that get 403.
#[derive(Debug, Serialize, ToSchema)]
pub struct WhoamiResponse {
    /// The tenant of the key (`None` = no tenant: a platform admin key).
    pub tenant_id: Option<String>,
    /// The role in the tenant: `read` | `write` | `admin` | `agent`.
    pub role: String,
    /// The platform admin flag (a platform admin for all tenants).
    pub is_admin: bool,
    /// The display name of the key.
    pub name: String,
}

/// `GET /v1/auth/whoami`: returns the caller's tenant, role, and admin flag.
/// Any authenticated key can call it. It reads only the `AuthenticatedKey` of
/// the request.
#[utoipa::path(
    get,
    path = "/v1/auth/whoami",
    summary = "The caller's tenant and role",
    description = "The tenant, the role and the admin flag of the caller's key. A UI uses it to show only the controls the key may use.",
    tag = "auth",
    responses(
        (status = 200, description = "The caller's identity + role", body = WhoamiResponse),
        (status = 401, description = "Invalid or revoked key. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn whoami(Extension(auth): Extension<AuthenticatedKey>) -> impl IntoResponse {
    Json(WhoamiResponse {
        tenant_id: auth.tenant_id.clone(),
        role: auth.permissions.clone(),
        is_admin: auth.is_admin,
        name: auth.name.clone(),
    })
}

/// `POST /v1/auth/refresh`: makes a new short-TTL key for the caller.
#[utoipa::path(
    post,
    path = "/v1/auth/refresh",
    summary = "Refresh a login key",
    description = "Replaces the caller's login key with a new short-lived key of the same scope. Only a key that a login minted can be refreshed, and only until the login session ends.",
    tag = "auth",
    responses(
        (status = 200, description = "Re-minted key returned once", body = LocalLoginResponse),
        (status = 400, description = "Key is not a refreshable login key. Codes: `not_refreshable`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "Invalid key, the account is disabled, or the login session has passed its absolute deadline. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 501, description = "The server cannot refresh a login key of this provider. Codes: `refresh_unsupported`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn refresh(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    let provider = state.oidc.clone();
    let checker = provider
        .as_deref()
        .map(|p| p as &dyn crate::oidc::IdpClaimsCheck);
    refresh_with(&state, auth, checker).await
}

/// The refresh, with the IdP group check as a parameter (CLOACINA-T-1082):
/// the configured provider in the route, a mock in tests.
pub(crate) async fn refresh_with(
    state: &AppState,
    auth: AuthenticatedKey,
    checker: Option<&dyn crate::oidc::IdpClaimsCheck>,
) -> axum::response::Response {
    let state = state.clone();
    let dal = cloacina::dal::DAL::new(state.database.clone());

    let info = match dal.api_keys().get_key(auth.key_id).await {
        Ok(Some(i)) => i,
        Ok(None) => return ApiError::unauthorized("key not found").into_response(),
        Err(e) => {
            warn!("refresh: get_key failed: {}", e);
            return ApiError::internal("refresh failed").into_response();
        }
    };

    let provenance = match info.issued_via.as_deref() {
        Some(p) => p.to_string(),
        None => {
            return ApiError::bad_request(
                "not_refreshable",
                "only minted login keys can be refreshed",
            )
            .into_response();
        }
    };

    // ---- local provider: re-check the account is still active ----
    if let Some(account_id) = provenance.strip_prefix("local:") {
        return refresh_local(&state, &dal, &auth, &info, &provenance, account_id).await;
    }

    // ---- oidc provider: re-mint inside the server-side login session --------
    if provenance.starts_with("oidc:") {
        return refresh_oidc(&state, &dal, &auth, &info, &provenance, checker).await;
    }

    // ---- unknown provenance prefix — not a refreshable login key ----
    ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        "refresh_unsupported",
        "refresh for this provider is not yet supported",
    )
    .into_response()
}

/// The refresh of a local login key: the account must still be active.
/// Else the function revokes the key and refuses it. The new key replaces
/// the old key, which the function revokes.
async fn refresh_local(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    auth: &AuthenticatedKey,
    info: &cloacina_service_dal::api_keys::ApiKeyInfo,
    provenance: &str,
    account_id: &str,
) -> axum::response::Response {
    let account_id = match uuid::Uuid::parse_str(account_id) {
        Ok(i) => i,
        Err(_) => return ApiError::internal("malformed key provenance").into_response(),
    };
    let active = matches!(
        dal.local_accounts().get_by_id(account_id).await,
        Ok(Some(ref a)) if a.is_active()
    );
    if !active {
        // Deprovisioned mid-session: kill the current key and deny.
        let _ = dal.api_keys().revoke_key(auth.key_id).await;
        crate::routes::auth::announce_key_revocation_or_warn(state).await;
        return ApiError::unauthorized("account is no longer active").into_response();
    }
    let principal = ResolvedPrincipal {
        tenant: info.tenant_id.clone(),
        role: info.permissions.clone(),
        provenance: provenance.to_string(),
        max_priority: info.max_priority,
    };
    match mint_for_principal(state, &principal, DEFAULT_MINTED_KEY_TTL).await {
        Ok((plaintext, new_info)) => {
            // Revoke the old key so only the fresh one is valid.
            let _ = dal.api_keys().revoke_key(auth.key_id).await;
            crate::routes::auth::announce_key_revocation_or_warn(state).await;
            info!(account_id = %account_id, "refresh: re-minted local session key");
            Json(LocalLoginResponse {
                key: plaintext,
                tenant_id: new_info.tenant_id,
                role: new_info.permissions,
                expires_at: new_info.expires_at.map(|t| t.to_rfc3339()),
            })
            .into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// The refresh of an OIDC login key, inside its login session on the
/// server. The session must be alive, and the IdP check must keep a role.
/// Else the function ends the session or the login and refuses the key.
/// The session moves to the new key before the function revokes the old
/// key.
async fn refresh_oidc(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    auth: &AuthenticatedKey,
    info: &cloacina_service_dal::api_keys::ApiKeyInfo,
    provenance: &str,
    checker: Option<&dyn crate::oidc::IdpClaimsCheck>,
) -> axum::response::Response {
    let (session, now) = match live_login_session(state, dal, auth).await {
        Ok(alive) => alive,
        Err(refused) => return *refused,
    };

    // The tenant comes from the persisted key row; the role from the
    // current allowlist run on the login's claims (CLOACINA-T-1082), never
    // from the request. `is_admin` is not a parameter of the mint path.
    let (role, max_priority) =
        match oidc_scope_at_refresh(state, checker, &session, info, now).await {
            Ok(OidcScope::Role(role, max_priority)) => (role, max_priority),
            Ok(OidcScope::EndRow(reason)) => {
                return end_oidc_row(state, dal, auth, provenance, reason).await;
            }
            Ok(OidcScope::EndLogin(reason)) => {
                return end_oidc_login(state, dal, auth, &session, provenance, reason).await;
            }
            Err(e) => return e.into_response(),
        };
    let principal = ResolvedPrincipal {
        tenant: info.tenant_id.clone(),
        role,
        provenance: provenance.to_string(),
        max_priority,
    };
    match mint_for_principal(state, &principal, DEFAULT_MINTED_KEY_TTL).await {
        Ok((plaintext, new_info)) => {
            rotate_to_new_key(state, dal, auth, provenance, plaintext, new_info).await
        }
        Err(e) => e.into_response(),
    }
}

/// The login session of the key of `auth`, while it is alive, and the time
/// of the check.
/// The session row is the authority on "is this login still alive". The
/// row can be absent (never opened, or logged out) or past its absolute
/// deadline. Then the function revokes the key, removes the session and
/// refuses the refresh: the user must go through the IdP again.
async fn live_login_session(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    auth: &AuthenticatedKey,
) -> Result<
    (
        cloacina_service_dal::oidc_sessions::LoginSession,
        chrono::DateTime<chrono::Utc>,
    ),
    Box<axum::response::Response>,
> {
    let session = match dal.oidc_sessions().get_login_session(auth.key_id).await {
        Ok(s) => s,
        Err(e) => {
            warn!("refresh: oidc session lookup failed: {}", e);
            return Err(Box::new(
                ApiError::internal("refresh failed").into_response(),
            ));
        }
    };
    let now = chrono::Utc::now();
    match session {
        Some(s) if s.expires_at.is_some_and(|deadline| deadline > now) => Ok((s, now)),
        _ => {
            // Session over: kill the key so the browser cannot keep using it
            // for the remainder of its TTL, and force a full re-auth.
            let _ = dal.api_keys().revoke_key(auth.key_id).await;
            let _ = dal.oidc_sessions().delete(auth.key_id).await;
            crate::routes::auth::announce_key_revocation_or_warn(state).await;
            Err(Box::new(
                ApiError::unauthorized("login session has expired — sign in again").into_response(),
            ))
        }
    }
}

/// Ends the session row of the key of `auth` for `reason`: the allowlist no
/// longer maps the tenant. It revokes the key and refuses the refresh.
async fn end_oidc_row(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    auth: &AuthenticatedKey,
    provenance: &str,
    reason: &'static str,
) -> axum::response::Response {
    let _ = dal.api_keys().revoke_key(auth.key_id).await;
    let _ = dal.oidc_sessions().delete(auth.key_id).await;
    crate::routes::auth::announce_key_revocation_or_warn(state).await;
    info!(provenance = %provenance, "refresh: OIDC session ended: {reason}");
    ApiError::unauthorized(reason).into_response()
}

/// Ends each row of the login of `session` for `reason`: the IdP ended the
/// login. It revokes each key of the login and refuses the refresh.
async fn end_oidc_login(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    auth: &AuthenticatedKey,
    session: &cloacina_service_dal::oidc_sessions::LoginSession,
    provenance: &str,
    reason: &'static str,
) -> axum::response::Response {
    end_login(state, dal, auth.key_id, session.login_id).await;
    info!(provenance = %provenance, "refresh: OIDC login ended: {reason}");
    ApiError::unauthorized(reason).into_response()
}

/// Moves the login session of the key of `auth` to the new key, then
/// revokes the old key. When the move fails, the old key stays valid and
/// the function revokes the new key: the caller can retry, and stays
/// logged in. The absolute deadline of the session does not change.
async fn rotate_to_new_key(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    auth: &AuthenticatedKey,
    provenance: &str,
    plaintext: String,
    new_info: cloacina_service_dal::api_keys::ApiKeyInfo,
) -> axum::response::Response {
    match dal.oidc_sessions().rotate(auth.key_id, new_info.id).await {
        Ok(true) => {}
        Ok(false) | Err(_) => {
            warn!("refresh: oidc session rotation failed — leaving old key valid");
            let _ = dal.api_keys().revoke_key(new_info.id).await;
            return ApiError::internal("refresh failed").into_response();
        }
    }
    let _ = dal.api_keys().revoke_key(auth.key_id).await;
    crate::routes::auth::announce_key_revocation_or_warn(state).await;
    info!(provenance = %provenance, "refresh: re-minted OIDC session key");
    Json(LocalLoginResponse {
        key: plaintext,
        tenant_id: new_info.tenant_id,
        role: new_info.permissions,
        expires_at: new_info.expires_at.map(|t| t.to_rfc3339()),
    })
    .into_response()
}

/// `POST /v1/auth/memberships`: gives the keys of the caller's OIDC login
/// again, one for each tenant that the login maps to now (CLOACINA-T-1598).
#[utoipa::path(
    post,
    path = "/v1/auth/memberships",
    summary = "The tenant memberships of a login",
    description = "Replaces each key of the caller's OIDC login with a new short-lived key, one for each tenant that the allowlist maps the identity to now. A tenant added after the sign-in gets a key. A tenant that the allowlist removed gets none, and its key is revoked. The deadline of the login session does not move.",
    tag = "auth",
    responses(
        (status = 200, description = "One key for each tenant of the login, returned once", body = Vec<OidcMembership>),
        (status = 400, description = "The key is not a key of an OIDC login with stored claims. Codes: `not_refreshable`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "Invalid key, the login session has passed its absolute deadline, the identity provider ended the login, or the identity maps to no tenant. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "Another request changed the keys of the login at the same time. Ask again with a live key of the login. Codes: `login_changed`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn memberships(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    let provider = state.oidc.clone();
    let checker = provider
        .as_deref()
        .map(|p| p as &dyn crate::oidc::IdpClaimsCheck);
    memberships_with(&state, auth, checker).await
}

/// The memberships route, with the IdP group check as a parameter: the
/// configured provider in the route, a mock in tests.
pub(crate) async fn memberships_with(
    state: &AppState,
    auth: AuthenticatedKey,
    checker: Option<&dyn crate::oidc::IdpClaimsCheck>,
) -> axum::response::Response {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let login = match login_of(state, &dal, auth.key_id).await {
        Ok(login) => login,
        Err(refusal) => return refusal.into_response(),
    };
    let principals = match principals_now(state, &dal, checker, auth.key_id, &login).await {
        Ok(principals) => principals,
        Err(refusal) => return refusal.into_response(),
    };
    match replace_login_keys(state, &dal, auth.key_id, &login, &principals).await {
        Ok(answer) => {
            info!(provenance = %login.provenance, memberships = answer.len(), "memberships: re-minted the keys of the login");
            Json(answer).into_response()
        }
        Err(refusal) => refusal.into_response(),
    }
}

/// The OIDC login of a key, as the memberships route reads it.
struct CallerLogin {
    /// The `issued_via` of the key: `oidc:<issuer>:<sub>`.
    provenance: String,
    login_id: uuid::Uuid,
    session: cloacina_service_dal::oidc_sessions::LoginSession,
}

fn memberships_failed(e: impl std::fmt::Display) -> ApiError {
    ApiError::internal_logged("memberships failed", e)
}

/// The live OIDC login of `key_id`, or the refusal to answer. A key that no
/// OIDC login minted gets `not_refreshable`. So does a session from before
/// CLOACINA-T-1082: it has no login id and no claims, and the server cannot
/// map it again. Its own key still refreshes.
async fn login_of(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    key_id: uuid::Uuid,
) -> Result<CallerLogin, ApiError> {
    let not_a_login = || {
        ApiError::bad_request(
            "not_refreshable",
            "only a key of an OIDC login has memberships",
        )
    };
    let info = match dal.api_keys().get_key(key_id).await {
        Ok(Some(i)) => i,
        Ok(None) => return Err(ApiError::unauthorized("key not found")),
        Err(e) => return Err(memberships_failed(e)),
    };
    let Some(provenance) = info.issued_via.filter(|p| p.starts_with("oidc:")) else {
        return Err(not_a_login());
    };
    let now = chrono::Utc::now();
    let session = match dal.oidc_sessions().get_login_session(key_id).await {
        Ok(Some(s)) if s.expires_at.is_some_and(|deadline| deadline > now) => s,
        Ok(_) => {
            // The session is over: the key must not live to the end of its TTL.
            end_login(state, dal, key_id, None).await;
            return Err(ApiError::unauthorized(
                "login session has expired — sign in again",
            ));
        }
        Err(e) => return Err(memberships_failed(e)),
    };
    let Some(login_id) = session.login_id else {
        return Err(not_a_login());
    };
    if session.claims.is_none() {
        return Err(not_a_login());
    }
    Ok(CallerLogin {
        provenance,
        login_id,
        session,
    })
}

/// The tenants and the roles of a login now: the current allowlist on the
/// claims of the login, never data from the request. A login that the IdP
/// ended, or that maps to no tenant, ends here.
async fn principals_now(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    checker: Option<&dyn crate::oidc::IdpClaimsCheck>,
    key_id: uuid::Uuid,
    login: &CallerLogin,
) -> Result<Vec<ResolvedPrincipal>, ApiError> {
    let ended = |reason: &'static str| ApiError::unauthorized(reason);
    let now = chrono::Utc::now();
    let reason = match login_claims_now(state, checker, &login.session, now).await {
        Ok(LoginClaims::Current(claims)) => {
            let principals = state
                .oidc_policy
                .resolve_all(&claims, &login.session.provider);
            if !principals.is_empty() {
                return Ok(principals);
            }
            "your identity is no longer mapped to any tenant — sign in again"
        }
        Ok(LoginClaims::NotStored) | Ok(LoginClaims::Unreadable) => {
            "the login session cannot be read — sign in again"
        }
        Ok(LoginClaims::Ended(reason)) => reason,
        Err(e) => return Err(e),
    };
    end_login(state, dal, key_id, Some(login.login_id)).await;
    info!(provenance = %login.provenance, "memberships: OIDC login ended: {reason}");
    Err(ended(reason))
}

/// Replaces the keys of a login with one new key for each of `principals`.
///
/// It mints each key and moves each row first, and revokes the old keys last.
/// So a call that loses against another call puts its part back
/// ([`put_back`]) and answers `login_changed`. The caller still holds a key
/// that works, or gets the keys of the other call.
async fn replace_login_keys(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    key_id: uuid::Uuid,
    login: &CallerLogin,
    principals: &[ResolvedPrincipal],
) -> Result<Vec<OidcMembership>, ApiError> {
    let changed = || ApiError::conflict("login_changed", LOGIN_CHANGED);

    // The group check can change the claims, the stored token and the time
    // of the check: a new row copies the row as it is now.
    let session = match dal.oidc_sessions().get_login_session(key_id).await {
        Ok(Some(s)) => s,
        Ok(None) => return Err(changed()),
        Err(e) => return Err(memberships_failed(e)),
    };

    // The keys that the login holds now, by tenant.
    let old_keys = dal
        .oidc_sessions()
        .login_key_ids(login.login_id)
        .await
        .map_err(memberships_failed)?;
    let held = keys_by_tenant(dal, &old_keys).await?;

    // The subject of the login, for the audit row of a tenant that it enters.
    let subject = session
        .claims
        .as_deref()
        .and_then(|raw| serde_json::from_str::<crate::oidc::IdentityClaims>(raw).ok())
        .map(|claims| claims.subject)
        .unwrap_or_default();

    let mut moved: Vec<(Option<uuid::Uuid>, uuid::Uuid)> = Vec::with_capacity(principals.len());
    let mut answer = Vec::with_capacity(principals.len());
    for p in principals {
        let principal = ResolvedPrincipal {
            tenant: p.tenant.clone(),
            role: p.role.clone(),
            provenance: login.provenance.clone(),
            max_priority: p.max_priority,
        };
        let (plaintext, new_info) =
            match mint_for_principal(state, &principal, DEFAULT_MINTED_KEY_TTL).await {
                Ok(minted) => minted,
                Err(e) => {
                    put_back(dal, &moved).await;
                    return Err(e);
                }
            };
        let old = held.get(&p.tenant).copied();
        let ok = match old {
            Some(old) => matches!(dal.oidc_sessions().rotate(old, new_info.id).await, Ok(true)),
            None => dal
                .oidc_sessions()
                .add_login_row(new_info.id, &session)
                .await
                .is_ok(),
        };
        if !ok {
            let _ = dal.api_keys().revoke_key(new_info.id).await;
            put_back(dal, &moved).await;
            warn!(provenance = %login.provenance, "memberships: the rows of the login changed during the call");
            return Err(changed());
        }
        if old.is_none() {
            note_entered_tenant(&new_info, &subject);
        }
        moved.push((old, new_info.id));
        answer.push(OidcMembership {
            key: plaintext,
            tenant: new_info.tenant_id.unwrap_or_default(),
            role: new_info.permissions,
        });
    }

    // Each old key stops. A row that did not move is the row of a tenant
    // that the allowlist no longer maps: it ends.
    for old in &old_keys {
        let _ = dal.oidc_sessions().delete(*old).await;
        let _ = dal.api_keys().revoke_key(*old).await;
    }
    crate::routes::auth::announce_key_revocation_or_warn(state).await;
    Ok(answer)
}

/// The tenant of each key of `keys`. A key with no row is not in the map.
async fn keys_by_tenant(
    dal: &cloacina::dal::DAL,
    keys: &[uuid::Uuid],
) -> Result<std::collections::HashMap<Option<String>, uuid::Uuid>, ApiError> {
    let mut held = std::collections::HashMap::new();
    for key_id in keys {
        if let Some(key) = dal
            .api_keys()
            .get_key(*key_id)
            .await
            .map_err(memberships_failed)?
        {
            held.insert(key.tenant_id, *key_id);
        }
    }
    Ok(held)
}

/// Notes the audit row of a tenant that a login enters after the sign-in
/// (CLOACINA-A-0027). It is the same `auth.login` row as at the sign-in,
/// with the key that the call minted.
fn note_entered_tenant(key: &cloacina_service_dal::api_keys::ApiKeyInfo, subject: &str) {
    crate::routes::audit::note_as(
        crate::routes::audit::Actor {
            key_id: key.id.to_string(),
            key_name: key.name.clone(),
            identity: key.issued_via.clone(),
        },
        key.tenant_id.as_deref(),
        crate::routes::audit::AuditEvent::ok(crate::routes::audit::actions::AUTH_LOGIN, subject)
            .detail(serde_json::json!({
                "via": "oidc",
                "role": key.permissions,
                "added_after_sign_in": true,
            })),
    );
}

const LOGIN_CHANGED: &str =
    "another request changed the keys of this login — ask again with a live key";

/// Undoes a memberships call that did not finish. A row that the call moved
/// goes back to its old key. The function deletes a row that the call
/// added, and revokes each key that the call minted.
async fn put_back(dal: &cloacina::dal::DAL, moved: &[(Option<uuid::Uuid>, uuid::Uuid)]) {
    for (old, new) in moved {
        match old {
            Some(old) => {
                let _ = dal.oidc_sessions().rotate(*new, *old).await;
            }
            None => {
                let _ = dal.oidc_sessions().delete(*new).await;
            }
        }
        let _ = dal.api_keys().revoke_key(*new).await;
    }
}

/// `POST /v1/auth/logout`: ends the caller's login. It revokes the caller's
/// key and, for an OIDC login, the key of each other tenant of that login
/// (CLOACINA-T-1598).
#[utoipa::path(
    post,
    path = "/v1/auth/logout",
    summary = "Log out",
    description = "Revokes the caller's key and forgets its refresh state. For a key of an OIDC login, it also revokes the key of each other tenant of that login.",
    tag = "auth",
    responses(
        (status = 200, description = "Logged out", body = LogoutResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn logout(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    // The rows of one OIDC login share its id. A local account and a pasted
    // key have no row: the logout ends the caller's key only.
    let login_id = match dal.oidc_sessions().get_login_session(auth.key_id).await {
        Ok(session) => session.and_then(|s| s.login_id),
        Err(e) => {
            warn!(key_id = %auth.key_id, "logout: the login session could not be read, so only the caller's key ends: {e}");
            None
        }
    };
    let keys = end_login(&state, &dal, auth.key_id, login_id).await;
    // One audit row for each tenant of the login, with the key of that
    // tenant. With no login, the middleware writes the row of the caller.
    if login_id.is_some() {
        for key_id in &keys {
            if let Ok(Some(key)) = dal.api_keys().get_key(*key_id).await {
                crate::routes::audit::note_as(
                    crate::routes::audit::Actor {
                        key_id: key.id.to_string(),
                        key_name: key.name.clone(),
                        identity: key.issued_via.clone(),
                    },
                    key.tenant_id.as_deref(),
                    crate::routes::audit::AuditEvent::ok_untargeted(
                        crate::routes::audit::actions::AUTH_LOGOUT,
                    ),
                );
            }
        }
    }
    info!(key_id = %auth.key_id, keys = keys.len(), "logout: each key of the login is revoked");
    Json(LogoutResponse {
        status: "logged_out".to_string(),
    })
    .into_response()
}
