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

//! The lifecycle of a login session: `/auth/refresh` and `/auth/logout`
//! (CLOACINA-T-0794).
//!
//! Both routes need **authentication**: the caller sends its current key.
//! `refresh` makes a new key with a short TTL before the current key expires.
//! `logout` revokes the key and removes the refresh state on the server.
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
//! It never comes from data that the caller sends. [`mint_for_principal`] has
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
    use cloacina::dal::unified::oidc_sessions::{encrypt_token_bound, refresh_token_aad};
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
    use cloacina::dal::unified::oidc_sessions::{decrypt_token_bound, refresh_token_aad};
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

/// The role of the next key of an OIDC session row. It is the current
/// allowlist on the claims of the login, after the hourly IdP group check when
/// that check is due (CLOACINA-T-1082). A row with no claims keeps the role of
/// its key.
// Cognitive complexity 49 (limit 25), 7 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn oidc_scope_at_refresh(
    state: &AppState,
    checker: Option<&dyn crate::oidc::IdpClaimsCheck>,
    session: &cloacina::dal::unified::oidc_sessions::LoginSession,
    key: &cloacina::dal::unified::api_keys::ApiKeyInfo,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<OidcScope, ApiError> {
    use crate::oidc::{ClaimsCheck, IdentityClaims};

    // Opened before CLOACINA-T-1082: the role of the key, to the deadline.
    let Some(raw) = session.claims.as_deref() else {
        return Ok(OidcScope::Role(key.permissions.clone(), key.max_priority));
    };
    let mut claims: IdentityClaims = match serde_json::from_str(raw) {
        Ok(c) => c,
        Err(e) => {
            warn!(key_id = %key.id, "oidc refresh: the stored login claims cannot be read: {e}");
            return Ok(OidcScope::EndRow(
                "the login session cannot be read — sign in again",
            ));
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
                            return Ok(OidcScope::EndLogin(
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
                        return Ok(OidcScope::EndLogin(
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

    let principals = state.oidc_policy.resolve_all(&claims, &session.provider);
    match principals.into_iter().find(|p| p.tenant == key.tenant_id) {
        Some(p) => Ok(OidcScope::Role(p.role, p.max_priority)),
        None => Ok(OidcScope::EndRow(
            "your identity is no longer mapped to this tenant — sign in again",
        )),
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LogoutResponse {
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
    info: &cloacina::dal::unified::api_keys::ApiKeyInfo,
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
    info: &cloacina::dal::unified::api_keys::ApiKeyInfo,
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
        cloacina::dal::unified::oidc_sessions::LoginSession,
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
    session: &cloacina::dal::unified::oidc_sessions::LoginSession,
    provenance: &str,
    reason: &'static str,
) -> axum::response::Response {
    let mut keys = vec![auth.key_id];
    if let Some(login_id) = session.login_id {
        keys.extend(
            dal.oidc_sessions()
                .delete_login(login_id)
                .await
                .unwrap_or_default(),
        );
    }
    let _ = dal.oidc_sessions().delete(auth.key_id).await;
    for key in keys {
        let _ = dal.api_keys().revoke_key(key).await;
    }
    crate::routes::auth::announce_key_revocation_or_warn(state).await;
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
    new_info: cloacina::dal::unified::api_keys::ApiKeyInfo,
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

/// `POST /v1/auth/logout`: revokes the caller's key and removes the refresh
/// state.
#[utoipa::path(
    post,
    path = "/v1/auth/logout",
    summary = "Log out",
    description = "Revokes the caller's key and forgets its refresh state.",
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
    // Revoke the minted key and forget any server-side refresh session
    // (the latter is a no-op for local accounts, which store none).
    let _ = dal.api_keys().revoke_key(auth.key_id).await;
    let _ = dal.oidc_sessions().delete(auth.key_id).await;
    crate::routes::auth::announce_key_revocation_or_warn(&state).await;
    info!(key_id = %auth.key_id, "logout — key revoked + refresh forgotten");
    Json(LogoutResponse {
        status: "logged_out".to_string(),
    })
    .into_response()
}
