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

//! The local login with username and password: CLOACINA-T-0796.
//!
//! `POST /v1/auth/local/login` is **public**: the caller has no bearer key yet.
//! The route checks a password against `local_accounts`. On success, it
//! makes a bearer key with a short TTL, tagged `issued_via =
//! local:<account_id>`. It uses `crate::identity::mint_for_principal`, which
//! works for each provider. The key goes through the `guard` middleware and
//! the authorization matcher, as each other key does.
//!
//! The server stores no refresh row for local accounts. The `local:<id>`
//! origin of the key and the `status` column of the account ARE the refresh
//! validity. `/auth/refresh` (CLOACINA-T-0794) checks them again.
//!
//! ## Brute-force throttle (CLOACINA-T-0923, closes COLLIERY-I-0117 OQ-13)
//!
//! Argon2id makes each guess expensive for the *server*. It does not limit
//! the number of guesses of an attacker. Thus the counters of
//! [`cloacina_service_dal::login_throttle`] gate each attempt, and record
//! each failure. The counters are in the database, not in a map per replica.
//! Thus a lockout holds across replicas. That module explains why there are
//! two keys (username and source IP).

use std::net::SocketAddr;

use crate::routes::json_body::ApiJson;

use axum::{
    Extension, Json,
    extract::{ConnectInfo, Path, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use utoipa::ToSchema;

use cloacina::security::audit;
use cloacina_api_types::common::ListResponse;
use cloacina_service_dal::login_throttle::{
    SCOPE_IP, SCOPE_USERNAME, ThrottlePolicy, ip_key, username_key,
};
use cloacina_service_dal::{LocalAccount, LoginOutcome};

use crate::AppState;
use crate::identity::{DEFAULT_MINTED_KEY_TTL, ResolvedPrincipal, mint_for_principal};
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use cloacina_service_dal::ServiceDal;

/// The settings of the brute-force throttle, which an operator can tune. The
/// server reads them once at start and keeps them on [`AppState`]
/// (CLOACINA-T-0923).
#[derive(Debug, Clone, Copy)]
pub struct LoginThrottleConfig {
    /// The policy per username: the primary defense.
    pub username: ThrottlePolicy,
    /// The policy per source IP, or `None` when the IP scope is off.
    pub ip: Option<ThrottlePolicy>,
    /// Whether the server trusts `X-Forwarded-For` to find the client IP.
    pub trust_proxy_headers: bool,
}

impl Default for LoginThrottleConfig {
    fn default() -> Self {
        Self {
            username: ThrottlePolicy::username_default(),
            ip: Some(ThrottlePolicy::ip_default()),
            trust_proxy_headers: false,
        }
    }
}

impl LoginThrottleConfig {
    /// Reads the throttle settings from the environment.
    ///
    /// - `CLOACINA_LOGIN_THROTTLE_USER_THRESHOLD` (default 5): the number of
    ///   failures in a row for one username before the username locks.
    /// - `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD` (default 50; **`0` turns the IP
    ///   scope off**): the number of failures in a row from one source address.
    /// - `CLOACINA_LOGIN_THROTTLE_BASE_LOCK_S` (default 30): the first lock
    ///   window. Each further failure doubles it.
    /// - `CLOACINA_LOGIN_THROTTLE_MAX_LOCK_S` (default 900): the backoff ceiling.
    ///   It is also the idle window after which the server forgets a counter.
    /// - `CLOACINA_TRUST_PROXY_HEADERS` (default off): see `client_ip`.
    ///
    /// **Behind a reverse proxy:** the socket peer is then the proxy for *each*
    /// user. Thus one shared IP counter covers the full deployment. Do one of
    /// these:
    /// - Set `CLOACINA_TRUST_PROXY_HEADERS=1` to use the real client addresses.
    ///   This is safe only when the proxy overwrites `X-Forwarded-For`.
    /// - Set `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD=0` to turn the IP scope off.
    ///   Then only the username scope applies.
    pub fn from_env() -> Self {
        fn num(var: &str, default: i64) -> i64 {
            std::env::var(var)
                .ok()
                .and_then(|v| v.trim().parse::<i64>().ok())
                .filter(|v| *v >= 0)
                .unwrap_or(default)
        }
        let base_lock = chrono::Duration::seconds(num("CLOACINA_LOGIN_THROTTLE_BASE_LOCK_S", 30));
        let max_lock = chrono::Duration::seconds(num("CLOACINA_LOGIN_THROTTLE_MAX_LOCK_S", 900));
        let decay = max_lock;

        let user_threshold = num("CLOACINA_LOGIN_THROTTLE_USER_THRESHOLD", 5).max(1) as i32;
        let ip_threshold = num("CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD", 50) as i32;

        Self {
            username: ThrottlePolicy {
                threshold: user_threshold,
                base_lock,
                max_lock,
                decay,
            },
            // The IP scope is a blunt instrument: cap its backoff at the
            // ceiling immediately rather than doubling, so a shared-NAT office
            // never compounds its way into an hours-long block.
            ip: (ip_threshold > 0).then_some(ThrottlePolicy {
                threshold: ip_threshold,
                base_lock: max_lock,
                max_lock,
                decay,
            }),
            trust_proxy_headers: matches!(
                std::env::var("CLOACINA_TRUST_PROXY_HEADERS")
                    .unwrap_or_default()
                    .trim(),
                "1" | "true" | "TRUE" | "yes"
            ),
        }
    }
}

/// Finds the client address for the IP counter.
///
/// The default is the **socket peer**, which a caller cannot forge. The server
/// reads `X-Forwarded-For` only when the operator turns it on. An
/// unauthenticated caller sets that header freely. If the server trusts it by
/// default, an attacker can use a new IP for each request, and avoid the
/// counter. The attacker can *also* forge failures for the address of
/// another person.
///
/// When the server trusts the header, it takes the left-most
/// entry: the original client as the first proxy recorded it. This is
/// correct only when that proxy overwrites the header and does not append to
/// it.
fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>, trust_proxy: bool) -> String {
    if trust_proxy
        && let Some(first) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return first.to_string();
    }
    peer.map(|p| p.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// The 429 answer for a throttled attempt, with `Retry-After`.
///
/// The answer is *the same* whether the username exists or not. An unknown
/// username counts failures as a real one does. Thus this status never tells
/// an attacker which usernames exist. Its status is not 401. Thus a locked-out
/// person (and the SPA) can tell "wrong password" from "wait and try again".
fn throttled_response(retry_after_secs: i64) -> Response {
    let mut resp = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "login_throttled",
        "too many failed login attempts — try again later",
    )
    .into_response();
    if let Ok(v) = HeaderValue::from_str(&retry_after_secs.max(1).to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, v);
    }
    resp
}

/// A local-login attempt. `tenant` selects the account namespace of a tenant
/// (`None` = a global account).
#[derive(Debug, Deserialize, ToSchema)]
pub struct LocalLoginRequest {
    /// The username of the account.
    pub username: String,
    /// The password of the account, in plain text.
    pub password: String,
    /// The tenant of the account. `None` selects a global account.
    #[serde(default)]
    pub tenant: Option<String>,
}

/// A successful local login. `key` is the new bearer key. The server shows it
/// exactly once. The SPA stores it (sessionStorage) and sends it as `Bearer`.
#[derive(Debug, Serialize, ToSchema)]
pub struct LocalLoginResponse {
    /// The new bearer key, in plain text. The server shows it once only.
    pub key: String,
    /// The tenant of the key. `None` for a key with no tenant.
    pub tenant_id: Option<String>,
    /// The role of the key, such as `read` or `admin`.
    pub role: String,
    /// The expiry of the key, an RFC 3339 timestamp. `None` when the key has no
    /// expiry.
    pub expires_at: Option<String>,
}

/// `POST /v1/auth/local/login`: checks a password, and makes a key with a
/// short TTL.
#[utoipa::path(
    post,
    path = "/v1/auth/local/login",
    summary = "Log in with a password",
    description = "Checks the username and password of a local account and mints a short-lived key for its tenant. After too many failed attempts the route answers 429 with a `Retry-After` header.",
    tag = "auth",
    request_body = LocalLoginRequest,
    responses(
        (status = 200, description = "Logged in. The minted key is in this answer only", body = LocalLoginResponse),
        (status = 401, description = "Invalid username or password. Codes: `unauthorized`.", body = cloacina_api_types::ErrorBody),
        (status = 429, description = "Too many failed attempts. The `Retry-After` header gives the wait in seconds. Codes: `login_throttled`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    )
)]
// Cognitive complexity 59 (limit 25), 17 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn local_login(
    State(state): State<AppState>,
    // `ConnectInfo` is read out of the extensions rather than extracted
    // directly: axum 0.8 has no optional impl for it, and this route must not
    // 500 when the router is driven without connect-info (tests, `oneshot`).
    // Absent peer just means the IP scope degrades to a single `unknown` key.
    extensions: Extensions,
    headers: HeaderMap,
    ApiJson(body): ApiJson<LocalLoginRequest>,
) -> impl IntoResponse {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let cfg = state.login_throttle;

    let peer = extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(a)| *a);
    let user_key = username_key(body.tenant.as_deref(), &body.username);
    let source_ip = client_ip(&headers, peer, cfg.trust_proxy_headers);
    let source_key = ip_key(&source_ip);

    // ---- gate: refuse locked keys BEFORE paying for an argon2 verify --------
    // Both scopes are checked; either one locked refuses the attempt.
    let mut scopes: Vec<(&str, &str, ThrottlePolicy)> =
        vec![(user_key.as_str(), SCOPE_USERNAME, cfg.username)];
    if let Some(p) = cfg.ip {
        scopes.push((source_key.as_str(), SCOPE_IP, p));
    }
    for (key, scope, _) in &scopes {
        match dal.login_throttle().locked_until(key).await {
            Ok(Some(until)) => {
                let secs = (until - chrono::Utc::now()).num_seconds();
                metrics::counter!("cloacina_auth_login_attempts_total", "outcome" => "throttled")
                    .increment(1);
                warn!(scope = %scope, retry_after_s = secs, "local login refused — throttled");
                return throttled_response(secs);
            }
            Ok(None) => {}
            // Fail OPEN on a throttle-store error, deliberately: the throttle
            // is a mitigation, not the authentication decision, and a DB blip
            // must not lock every user out of the platform. The failure is
            // logged, and the password check below still has to pass.
            Err(e) => warn!("login throttle lookup failed (allowing attempt): {}", e),
        }
    }

    let outcome = match dal
        .local_accounts()
        .authenticate(&body.username, &body.password, body.tenant.as_deref())
        .await
    {
        Ok(o) => o,
        Err(e) => {
            warn!("local login DB error: {}", e);
            return ApiError::internal("login failed").into_response();
        }
    };

    let account = match outcome {
        LoginOutcome::Ok(a) => a,
        // Same opaque error for unknown user / wrong password / disabled — no
        // enumeration. `authenticate` also burns an equivalent argon2 verify
        // for an unknown username so the two are indistinguishable by timing.
        LoginOutcome::Denied => {
            // Record against BOTH scopes. Note this counts failures for
            // usernames that do not exist exactly like real ones — that is
            // what keeps the eventual 429 from leaking account existence.
            let now = chrono::Utc::now();
            let mut lock_expiry: Option<i64> = None;
            for (key, scope, policy) in &scopes {
                match dal
                    .login_throttle()
                    .record_failure(key, scope, *policy)
                    .await
                {
                    Ok(st) => {
                        if let Some(until) = st.locked_until.filter(|t| *t > now) {
                            let secs = (until - now).num_seconds();
                            // Report the longest live lock, so `Retry-After` is
                            // never optimistic about when the caller may return.
                            lock_expiry = Some(lock_expiry.map_or(secs, |c: i64| c.max(secs)));
                            // Audit + count the lock EDGE only: while a lock
                            // holds, every further attempt would otherwise
                            // re-emit the same incident.
                            if st.newly_locked {
                                audit::log_login_lockout(key, scope, st.failure_count, secs);
                                metrics::counter!("cloacina_auth_login_lockouts_total", "scope" => (*scope).to_string())
                                    .increment(1);
                            }
                        }
                    }
                    Err(e) => warn!("login throttle record failed: {}", e),
                }
            }
            // The attempt that crosses the threshold is answered with the 429,
            // not a 401 that would leave the caller unaware they are now
            // locked. This is not an enumeration leak: an unknown username
            // reaches the identical 429 on the identical attempt number.
            if let Some(secs) = lock_expiry {
                metrics::counter!("cloacina_auth_login_attempts_total", "outcome" => "throttled")
                    .increment(1);
                return throttled_response(secs);
            }
            metrics::counter!("cloacina_auth_login_attempts_total", "outcome" => "denied")
                .increment(1);
            return ApiError::unauthorized("invalid username or password").into_response();
        }
    };

    // ---- success: the legitimate user must not inherit their own failures ---
    // Only the username counter is cleared. The IP counter is left to decay:
    // clearing it on success would let an attacker who holds one valid account
    // reset the spray counter at will (see the DAL module docs).
    if let Err(e) = dal.login_throttle().clear(&user_key).await {
        warn!("login throttle clear failed: {}", e);
    }
    // Opportunistic hygiene — keeps the table bounded without a sweeper task.
    let _ = dal.login_throttle().prune_idle(cfg.username.decay).await;

    let principal = ResolvedPrincipal {
        tenant: account.tenant_id.clone(),
        role: account.role.clone(),
        provenance: format!("local:{}", account.id),
        // CLOACINA-T-1123: a local account has the default of its role.
        max_priority: None,
    };

    match mint_for_principal(&state, &principal, DEFAULT_MINTED_KEY_TTL).await {
        Ok((plaintext, info)) => {
            metrics::counter!("cloacina_auth_login_attempts_total", "outcome" => "ok").increment(1);
            info!(
                account_id = %account.id,
                tenant = ?account.tenant_id,
                role = %account.role,
                "local login succeeded — minted short-TTL key"
            );
            // The audit row of a login names the key the login minted.
            audit_record::note_as(
                audit_record::Actor {
                    key_id: info.id.to_string(),
                    key_name: info.name.clone(),
                    identity: info.issued_via.clone(),
                },
                info.tenant_id.as_deref(),
                AuditEvent::ok(audit_record::actions::AUTH_LOGIN, account.username.as_str())
                    .detail(serde_json::json!({ "via": "local", "role": info.permissions })),
            );
            (
                StatusCode::OK,
                Json(LocalLoginResponse {
                    key: plaintext,
                    tenant_id: info.tenant_id,
                    role: info.permissions,
                    expires_at: info.expires_at.map(|t| t.to_rfc3339()),
                }),
            )
                .into_response()
        }
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Tenant-admin local-account management (CLOACINA-T-0797). All routes are
// `accounts.manage` in the tenant of the path, so the caller is already confined
// to `{tenant_id}`; the DAL list/update calls are additionally tenant-scoped.
// ---------------------------------------------------------------------------

/// Makes a local account in a tenant.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateAccountRequest {
    /// The username of the new account.
    pub username: String,
    /// The password of the new account, in plain text.
    pub password: String,
    /// The role of the account in the tenant: `read`, `write` or `admin`.
    pub role: String,
}

/// Resets the password of a local account. Only an admin resets a password.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ResetPasswordRequest {
    /// The new password, in plain text.
    pub password: String,
}

/// The public view of a local account (never the password hash).
#[derive(Debug, Serialize, ToSchema)]
pub struct AccountInfo {
    /// The id of the account, a UUID.
    pub id: String,
    /// The username of the account.
    pub username: String,
    /// The role of the account in the tenant.
    pub role: String,
    /// The status of the account. A new account is `active`.
    pub status: String,
}

/// The outcome of a disable or a reset.
#[derive(Debug, Serialize, ToSchema)]
pub struct AccountActionResponse {
    /// What the action did: `disabled` or `password_reset`.
    pub status: String,
    /// The id of the account, a UUID.
    pub id: String,
}

fn to_account_info(a: LocalAccount) -> AccountInfo {
    AccountInfo {
        id: a.id.to_string(),
        username: a.username,
        role: a.role,
        status: a.status,
    }
}

/// `POST /v1/tenants/{tenant_id}/accounts`: makes a local account in a tenant.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/accounts",
    summary = "Create a local account",
    description = "A username and password that can log in to this tenant with the given role.",
    tag = "auth",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    request_body = CreateAccountRequest,
    responses(
        (status = 201, description = "Account created", body = AccountInfo),
        (status = 400, description = "The role is not one of read, write, admin. Codes: `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn create_account(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
    ApiJson(body): ApiJson<CreateAccountRequest>,
) -> impl IntoResponse {
    // CLOACINA-T-1055: an account holds one of the roles a person may hold.
    // An unknown role would grant nothing; `agent` is for API keys only.
    if !crate::routes::authz::Role::parse(&body.role).is_some_and(|r| r.is_for_people()) {
        return ApiError::bad_request("invalid_request", "role must be one of read, write, admin")
            .into_response();
    }
    let dal = cloacina::dal::DAL::new(state.database.clone());
    match dal
        .local_accounts()
        .create(&body.username, &body.password, Some(&tenant_id), &body.role)
        .await
    {
        Ok(a) => {
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(audit_record::actions::ACCOUNT_CREATE, a.id.to_string())
                    .detail(serde_json::json!({ "username": a.username, "role": a.role })),
            );
            (StatusCode::CREATED, Json(to_account_info(a))).into_response()
        }
        Err(e) => {
            warn!("create local account failed: {}", e);
            ApiError::internal("failed to create account").into_response()
        }
    }
}

/// `GET /v1/tenants/{tenant_id}/accounts`: lists the local accounts of a tenant.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/accounts",
    summary = "List the local accounts of a tenant",
    description = "The ID, username, role and status of each account. No password hashes.",
    tag = "auth",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "Tenant local accounts (no hashes)", body = ListResponse<AccountInfo>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_accounts(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    match dal.local_accounts().list_for_tenant(Some(&tenant_id)).await {
        Ok(accounts) => {
            let items: Vec<AccountInfo> = accounts.into_iter().map(to_account_info).collect();
            Json(ListResponse::new(items)).into_response()
        }
        Err(e) => {
            warn!("list local accounts failed: {}", e);
            ApiError::internal("failed to list accounts").into_response()
        }
    }
}

/// `DELETE /v1/tenants/{tenant_id}/accounts/{account_id}`: disables an account.
/// A disable keeps the history; it is not a hard delete. The same transaction
/// revokes the keys of the account's logins. The revocation notice clears them
/// from the key cache of each server (CLOACINA-T-1423).
#[utoipa::path(
    delete,
    path = "/v1/tenants/{tenant_id}/accounts/{account_id}",
    summary = "Disable a local account",
    description = "The account can no longer log in, and the keys that its logins made are revoked at once. The account is not deleted, so its history stays.",
    tag = "auth",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("account_id" = String, Path, description = "Account UUID"),
    ),
    responses(
        (status = 200, description = "Account disabled", body = AccountActionResponse),
        (status = 400, description = "Invalid account ID. Codes: `invalid_account_id`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Account not found in this tenant. Codes: `account_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn disable_account(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, account_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let id = match uuid::Uuid::parse_str(&account_id) {
        Ok(i) => i,
        Err(_) => {
            return ApiError::bad_request("invalid_account_id", "invalid account ID format")
                .into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(state.database.clone());
    match dal
        .local_accounts()
        .disable_and_revoke_keys(id, &tenant_id)
        .await
    {
        Ok(Some(revoked)) => {
            // The keys of the account are revoked in the database: clear the
            // key cache of each server (CLOACINA-T-1423).
            if revoked > 0 {
                crate::routes::auth::announce_key_revocation_or_warn(&state).await;
            }
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(audit_record::actions::ACCOUNT_DISABLE, account_id.as_str()),
            );
            Json(AccountActionResponse {
                status: "disabled".to_string(),
                id: account_id,
            })
            .into_response()
        }
        Ok(None) => ApiError::not_found("account_not_found", "account not found in this tenant")
            .into_response(),
        Err(e) => {
            warn!("disable local account failed: {}", e);
            ApiError::internal("failed to disable account").into_response()
        }
    }
}

/// `POST /v1/tenants/{tenant_id}/accounts/{account_id}/password`: a password
/// reset by an admin.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/accounts/{account_id}/password",
    summary = "Reset the password of a local account",
    description = "Sets a new password for the account.",
    tag = "auth",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("account_id" = String, Path, description = "Account UUID"),
    ),
    request_body = ResetPasswordRequest,
    responses(
        (status = 200, description = "Password reset", body = AccountActionResponse),
        (status = 400, description = "Invalid account ID. Codes: `invalid_account_id`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Account not found in this tenant. Codes: `account_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn reset_password(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, account_id)): Path<(String, String)>,
    ApiJson(body): ApiJson<ResetPasswordRequest>,
) -> impl IntoResponse {
    let id = match uuid::Uuid::parse_str(&account_id) {
        Ok(i) => i,
        Err(_) => {
            return ApiError::bad_request("invalid_account_id", "invalid account ID format")
                .into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(state.database.clone());
    match dal
        .local_accounts()
        .set_password(id, &tenant_id, &body.password)
        .await
    {
        Ok(true) => {
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(
                    audit_record::actions::ACCOUNT_PASSWORD_RESET,
                    account_id.as_str(),
                ),
            );
            Json(AccountActionResponse {
                status: "password_reset".to_string(),
                id: account_id,
            })
            .into_response()
        }
        Ok(false) => ApiError::not_found("account_not_found", "account not found in this tenant")
            .into_response(),
        Err(e) => {
            warn!("reset local account password failed: {}", e);
            ApiError::internal("failed to reset password").into_response()
        }
    }
}
