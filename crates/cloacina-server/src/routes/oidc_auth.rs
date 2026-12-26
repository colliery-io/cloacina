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

//! The OIDC browser login: `/auth/oidc/login` and `/auth/callback`
//! (CLOACINA-T-0790).
//!
//! Both routes are **public**: the user has no bearer key yet. `login`
//! redirects to the IdP with PKCE, state and nonce. `callback` exchanges the
//! code and validates the ID token. It checks the signature through JWKS,
//! `iss`, `aud`, `exp` and the nonce, all in `OidcProvider::complete_login`.
//! It maps the identity to a principal through the allowlist that the platform
//! admin owns, and makes a key with a short TTL. Both routes return 501 when
//! the server has no OIDC settings.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
};
use serde::Deserialize;
use tracing::{info, warn};

use base64::Engine as _;

use crate::AppState;
use crate::identity::{DEFAULT_MINTED_KEY_TTL, mint_for_principal};
use crate::routes::error::ApiError;
use crate::routes::session::oidc_session_max_age;
use cloacina_service_dal::ServiceDal;

/// One tenant membership of an OIDC login: a key for one tenant that the
/// identity maps to. The callback and `/v1/auth/memberships` answer a list
/// of them.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct OidcMembership {
    /// The plaintext key. The server shows it only this once.
    pub(crate) key: String,
    /// The tenant of the key.
    pub(crate) tenant: String,
    /// The role of the key.
    pub(crate) role: String,
}

fn oidc_disabled() -> axum::response::Response {
    ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        "oidc_disabled",
        "OIDC login is not configured on this server",
    )
    .into_response()
}

/// `GET /v1/auth/oidc/login`: starts the authorization-code and PKCE flow.
#[utoipa::path(
    get,
    path = "/v1/auth/oidc/login",
    summary = "Start an OIDC login",
    description = "Starts the authorization-code flow with PKCE and redirects the browser to the identity provider.",
    tag = "auth",
    responses(
        (status = 303, description = "Redirect to the authorization page of the identity provider"),
        (status = 500, description = "The login could not start. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 501, description = "The server has no OIDC login. Codes: `oidc_disabled`.", body = cloacina_api_types::ErrorBody),
    ),
)]
pub async fn oidc_login(State(state): State<AppState>) -> impl IntoResponse {
    let Some(provider) = state.oidc.as_ref() else {
        return oidc_disabled();
    };
    let start = match provider.begin_login() {
        Ok(s) => s,
        Err(e) => {
            warn!("oidc begin_login failed: {e}");
            return ApiError::internal("oidc login failed").into_response();
        }
    };
    state
        .oidc_login
        .put(start.state.clone(), start.nonce, start.pkce_verifier)
        .await;
    axum::response::Redirect::to(&start.auth_url).into_response()
}

/// The query parameters of `GET /v1/auth/callback`, from the identity provider.
#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    /// The authorization code from the identity provider.
    pub code: Option<String>,
    /// The state of the login that `/v1/auth/oidc/login` started.
    pub state: Option<String>,
    /// The error from the identity provider, if any.
    pub error: Option<String>,
}

/// `GET /v1/auth/callback`: the IdP redirects here with `code` and `state`.
#[utoipa::path(
    get,
    path = "/v1/auth/callback",
    summary = "Finish an OIDC login",
    description = "The identity provider redirects here. The server checks the login, maps the identity to tenants with the allowlist (`CLOACINA_OIDC_MAP`) and mints one short-lived key for each tenant. With `CLOACINA_OIDC_SUCCESS_REDIRECT` set, it redirects there with the keys in the URL fragment; else it answers them as JSON.",
    tag = "auth",
    params(
        ("code" = Option<String>, Query, description = "The authorization code from the identity provider"),
        ("state" = Option<String>, Query, description = "The state of the login that `/v1/auth/oidc/login` started"),
        ("error" = Option<String>, Query, description = "The error from the identity provider, if any"),
    ),
    responses(
        (status = 200, description = "One key for each tenant the identity maps to (when no success redirect is set)", body = Vec<OidcMembership>),
        (status = 303, description = "Redirect to `CLOACINA_OIDC_SUCCESS_REDIRECT`, with the memberships in the URL fragment as `#memberships=<base64url JSON>`"),
        (status = 400, description = "The callback has no `code` or no `state`. Codes: `invalid_callback`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "The identity provider sent an error, the login state is unknown, used or expired, or the login failed. Codes: `unauthorized`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The identity matches no rule of the tenant allowlist. Codes: `identity_not_mapped`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 501, description = "The server has no OIDC login. Codes: `oidc_disabled`.", body = cloacina_api_types::ErrorBody),
    ),
)]
// Cognitive complexity 46 (limit 25), 11 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn oidc_callback(
    State(state): State<AppState>,
    Query(q): Query<CallbackQuery>,
) -> impl IntoResponse {
    let Some(provider) = state.oidc.as_ref() else {
        return oidc_disabled();
    };
    if let Some(err) = q.error {
        warn!("oidc callback error from IdP: {err}");
        return ApiError::unauthorized("identity provider returned an error").into_response();
    }
    let (Some(code), Some(flow_state)) = (q.code, q.state) else {
        return ApiError::bad_request("invalid_callback", "missing code or state").into_response();
    };

    // Single-use lookup of the in-flight login (state -> nonce + PKCE verifier).
    // A missing/expired/replayed state fails closed (CSRF / replay defense).
    let Some((nonce, pkce_verifier)) = state.oidc_login.take(&flow_state).await else {
        return ApiError::unauthorized("invalid or expired login state").into_response();
    };

    let crate::oidc::CompletedLogin {
        claims,
        refresh_token,
    } = match provider.complete_login(code, nonce, pkce_verifier).await {
        Ok(c) => c,
        Err(e) => {
            warn!("oidc complete_login failed: {e}");
            return ApiError::unauthorized("OIDC login failed").into_response();
        }
    };

    // CLOACINA-T-1066: an email the IdP did not mark verified matches no
    // `domain:` rule, and no `email:` rule (CLOACINA-T-1521). Say so, so an
    // operator sees why such a login is denied.
    if claims.email.is_some() && claims.email_verified != Some(true) {
        warn!(
            subject = %claims.subject,
            email_verified = ?claims.email_verified,
            "oidc: the email is not verified, so no domain: or email: rule applies to this login"
        );
    }

    // A single sign-in may grant several tenant memberships (one IdP identity →
    // {tenant, role} set). Mint a scoped key for each; the SPA lets the user
    // pick which to enter. Unmapped → denied.
    let principals = state
        .oidc_policy
        .resolve_all(&claims, &provider.config.issuer_url);
    if principals.is_empty() {
        return ApiError::forbidden(
            "identity_not_mapped",
            "your identity is not mapped to any tenant",
        )
        .into_response();
    }

    // CLOACINA-T-0923: open a server-side login session per minted key. Its
    // `expires_at` is the session's ABSOLUTE deadline — `/v1/auth/refresh`
    // rotates the key inside that window (with the current allowlist, and an
    // hourly IdP check when a refresh token is stored), and past it a full
    // re-auth is forced. Without this row refresh has nothing to
    // authorize against and stays a 501, which is exactly the state CLOACINA-T-0923
    // found: a 15-minute hard logout.
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let session_deadline = chrono::Utc::now()
        + chrono::Duration::from_std(oidc_session_max_age())
            .unwrap_or_else(|_| chrono::Duration::hours(8));

    // CLOACINA-T-1082: the rows of this login share one id, the claims and
    // the IdP refresh token, so each refresh runs the current map on the
    // claims and the groups are checked at the IdP each hour.
    let login_id = uuid::Uuid::new_v4();
    let stored_claims = serde_json::to_string(&claims).unwrap_or_default();
    let refresh_enc =
        crate::routes::session::seal_refresh_token(refresh_token.as_deref(), login_id);

    let mut memberships = Vec::with_capacity(principals.len());
    for p in &principals {
        match mint_for_principal(&state, p, DEFAULT_MINTED_KEY_TTL).await {
            Ok((plaintext, info)) => {
                if let Err(e) = dal
                    .oidc_sessions()
                    .create_login_session(
                        info.id,
                        &provider.config.issuer_url,
                        session_deadline,
                        login_id,
                        &stored_claims,
                        refresh_enc.clone(),
                    )
                    .await
                {
                    // Fail closed on the *session*, not the login: the key is
                    // already minted and usable for its 15 minutes; the user
                    // simply cannot refresh it. Better a short session than a
                    // failed sign-in.
                    warn!("oidc session persist failed (login not refreshable): {e}");
                }
                // The audit row of a login names the key the login minted:
                // one row for each tenant the identity is mapped to.
                crate::routes::audit::note_as(
                    crate::routes::audit::Actor {
                        key_id: info.id.to_string(),
                        key_name: info.name.clone(),
                        identity: info.issued_via.clone(),
                    },
                    info.tenant_id.as_deref(),
                    crate::routes::audit::AuditEvent::ok(
                        crate::routes::audit::actions::AUTH_LOGIN,
                        claims.subject.as_str(),
                    )
                    .detail(serde_json::json!({ "via": "oidc", "role": info.permissions })),
                );
                memberships.push(OidcMembership {
                    key: plaintext,
                    tenant: info.tenant_id.unwrap_or_default(),
                    role: info.permissions,
                })
            }
            Err(e) => return e.into_response(),
        }
    }
    info!(subject = %claims.subject, memberships = memberships.len(), "OIDC login succeeded — minted key(s)");

    // When a UI success-redirect is configured (the browser flow), hand the
    // membership set to the SPA via the URL fragment (base64url of the JSON — a
    // fragment is never sent to a server or logged). Otherwise return JSON.
    let payload = serde_json::to_string(&memberships).unwrap_or_else(|_| "[]".to_string());
    match std::env::var("CLOACINA_OIDC_SUCCESS_REDIRECT") {
        Ok(redirect) if !redirect.is_empty() => {
            let frag = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.as_bytes());
            axum::response::Redirect::to(&format!("{redirect}#memberships={frag}")).into_response()
        }
        _ => Json(memberships).into_response(),
    }
}
