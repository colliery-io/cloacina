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

//! Agent capacity limits: an admin default and exceptions per tenant
//! (CLOACINA-T-0808, COLLIERY-I-0126). The global default is a server setting
//! (`CLOACINA_DEFAULT_MAX_AGENTS`, on `AppState`). These routes manage the
//! *exceptions* that an admin grants to a tenant (for example default 4,
//! acme 6). They also report the *effective* limit: the exception if one
//! exists, else the default. The provision API (CLOACINA-T-0809) and the autoscaler
//! (CLOACINA-T-0811) do not go above this limit.
//!
//! The priority limit of a tenant is here too (CLOACINA-T-1813):
//! `/v1/tenants/{tenant_id}/limits/priority`. It is the best priority that the
//! work of the tenant can have, and 0 is no limit.
//!
//! Authorization (NFR-004, applied by the authz table; the server does not
//! trust the client):
//! - `POST` / `PUT` / `DELETE` set or clear a limit → **platform admin only**
//!   (`platform + admin`).
//! - `GET` reads the limit → **read in the tenant**. A caller can
//!   read only the limit of its own tenant. The server refuses other tenants.

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use tracing::warn;

use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::json_body::ApiJson;
use crate::tenants_file::guard::{self, Write};

// CLOACINA-T-1287: the DTOs live in the shared wire-contract crate so
// cloacina-client sends and reads the same types.
pub use cloacina_api_types::{
    SetAgentLimitRequest, SetTenantPriorityLimitRequest, TenantAgentLimitInfo,
    TenantPriorityLimitInfo,
};
use cloacina_service_dal::ServiceDal;

/// Makes the full limit view of a tenant: default, exception and effective
/// limit.
async fn limit_info(state: &AppState, tenant_id: &str) -> Result<TenantAgentLimitInfo, ApiError> {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let tenant_override = dal
        .agent_limits()
        .get_tenant_limit(tenant_id)
        .await
        .map_err(|e| {
            warn!("agent limit lookup failed: {}", e);
            ApiError::internal("failed to read agent limit")
        })?;
    let default = state.default_max_agents;
    Ok(TenantAgentLimitInfo {
        tenant_id: tenant_id.to_string(),
        default_max_agents: default,
        tenant_override,
        effective_limit: tenant_override.unwrap_or(default),
    })
}

/// `POST /v1/tenants/{tenant_id}/limits`: sets the agent-capacity exception of
/// a tenant. Platform admin only (the authz table needs `platform + admin`).
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/limits",
    summary = "Set the agent limit of a tenant",
    description = "Sets an exception to the default limit for this tenant.",
    tag = "fleet",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    request_body = SetAgentLimitRequest,
    responses(
        (status = 200, description = "Exception set; returns the effective limit", body = TenantAgentLimitInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The tenants file declares the tenant. Platform admins are refused too. Codes: `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn set_tenant_limit(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
    ApiJson(body): ApiJson<SetAgentLimitRequest>,
) -> impl IntoResponse {
    if let Err(e) = guard::guard(&state, Write::Tenant(&tenant_id)).await {
        return e.into_response();
    }
    let dal = cloacina::dal::DAL::new(state.database.clone());
    if let Err(e) = dal
        .agent_limits()
        .set_tenant_limit(&tenant_id, body.max_agents)
        .await
    {
        warn!("set agent limit failed: {}", e);
        return ApiError::internal("failed to set agent limit").into_response();
    }
    audit_record::note(
        Some(&tenant_id),
        AuditEvent::ok(audit_record::actions::LIMIT_SET, tenant_id.as_str())
            .detail(serde_json::json!({ "max_agents": body.max_agents })),
    );
    match limit_info(&state, &tenant_id).await {
        Ok(info) => (StatusCode::OK, Json(info)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `GET /v1/tenants/{tenant_id}/limits`: the effective agent-capacity limit of
/// the tenant. A read in the tenant: a caller can read only the limit of its
/// own tenant.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/limits",
    summary = "Read the agent limit of a tenant",
    description = "The effective limit on the agents of the tenant, and whether it is the default or an exception.",
    tag = "fleet",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "The tenant's effective agent-capacity limit", body = TenantAgentLimitInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_tenant_limit(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    match limit_info(&state, &tenant_id).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `DELETE /v1/tenants/{tenant_id}/limits`: removes the exception of a tenant,
/// so the default applies again. Platform admin only.
#[utoipa::path(
    delete,
    path = "/v1/tenants/{tenant_id}/limits",
    summary = "Clear the agent limit of a tenant",
    description = "Removes the exception; the default limit applies again.",
    tag = "fleet",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "Exception cleared; returns the effective (default) limit", body = TenantAgentLimitInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The tenants file declares the tenant. Platform admins are refused too. Codes: `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn clear_tenant_limit(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = guard::guard(&state, Write::Tenant(&tenant_id)).await {
        return e.into_response();
    }
    let dal = cloacina::dal::DAL::new(state.database.clone());
    if let Err(e) = dal.agent_limits().clear_tenant_limit(&tenant_id).await {
        warn!("clear agent limit failed: {}", e);
        return ApiError::internal("failed to clear agent limit").into_response();
    }
    audit_record::note(
        Some(&tenant_id),
        AuditEvent::ok(audit_record::actions::LIMIT_CLEAR, tenant_id.as_str()),
    );
    match limit_info(&state, &tenant_id).await {
        Ok(info) => (StatusCode::OK, Json(info)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// Stores the priority limit of a tenant and writes the audit note. The clear
/// of a limit stores 0.
async fn store_priority_limit(
    state: &AppState,
    tenant_id: String,
    max_priority: u8,
    event: AuditEvent,
) -> axum::response::Response {
    if let Err(e) = guard::guard(state, Write::Tenant(&tenant_id)).await {
        return e.into_response();
    }
    let dal = cloacina::dal::DAL::new(state.database.clone());
    if let Err(e) = dal
        .tenant_settings()
        .set_max_priority(&tenant_id, max_priority)
        .await
    {
        warn!("set priority limit failed: {}", e);
        return ApiError::internal("failed to set the priority limit").into_response();
    }
    audit_record::note(Some(&tenant_id), event);
    Json(TenantPriorityLimitInfo {
        tenant_id,
        max_priority,
    })
    .into_response()
}

/// `PUT /v1/tenants/{tenant_id}/limits/priority`: sets the best priority that
/// the work of the tenant can have. Platform admin only.
#[utoipa::path(
    put,
    path = "/v1/tenants/{tenant_id}/limits/priority",
    summary = "Set the priority limit of a tenant",
    description = "Sets the best priority that the work of the tenant can have, 0 to 10. 0 is the best priority, so 0 is no limit. A run that asks for a better priority runs at the limit.",
    tag = "tenants",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    request_body = SetTenantPriorityLimitRequest,
    responses(
        (status = 200, description = "Limit stored; returns the limit of the tenant", body = TenantPriorityLimitInfo),
        (status = 400, description = "The body is not valid JSON, or the priority is not 0 to 10. Codes: `invalid_request`, `invalid_priority`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The tenants file declares the tenant. Platform admins are refused too. Codes: `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn set_tenant_priority_limit(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
    ApiJson(body): ApiJson<SetTenantPriorityLimitRequest>,
) -> impl IntoResponse {
    if let Err(message) = cloacina_api_types::validate_priority(i64::from(body.max_priority)) {
        return ApiError::bad_request("invalid_priority", message).into_response();
    }
    let event = AuditEvent::ok(
        audit_record::actions::PRIORITY_LIMIT_SET,
        tenant_id.as_str(),
    )
    .detail(serde_json::json!({ "max_priority": body.max_priority }));
    store_priority_limit(&state, tenant_id, body.max_priority, event).await
}

/// `GET /v1/tenants/{tenant_id}/limits/priority`: the best priority that the
/// work of the tenant can have. Each member of the tenant can read it.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/limits/priority",
    summary = "Read the priority limit of a tenant",
    description = "The best priority that the work of the tenant can have, 0 to 10. 0 is no limit. A tenant with no setting has 0.",
    tag = "tenants",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "The priority limit of the tenant", body = TenantPriorityLimitInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_tenant_priority_limit(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    match crate::priority_authority::tenant_limit(&state.database, &tenant_id).await {
        Ok(max_priority) => Json(TenantPriorityLimitInfo {
            tenant_id,
            max_priority,
        })
        .into_response(),
        Err(e) => {
            warn!("priority limit lookup failed: {}", e);
            ApiError::internal("failed to read the priority limit").into_response()
        }
    }
}

/// `DELETE /v1/tenants/{tenant_id}/limits/priority`: removes the priority
/// limit of a tenant. Platform admin only.
#[utoipa::path(
    delete,
    path = "/v1/tenants/{tenant_id}/limits/priority",
    summary = "Clear the priority limit of a tenant",
    description = "Removes the limit: the work of the tenant can have each priority.",
    tag = "tenants",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "Limit cleared; returns the limit of the tenant, which is 0", body = TenantPriorityLimitInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The tenants file declares the tenant. Platform admins are refused too. Codes: `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn clear_tenant_priority_limit(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    let event = AuditEvent::ok(
        audit_record::actions::PRIORITY_LIMIT_CLEAR,
        tenant_id.as_str(),
    );
    store_priority_limit(
        &state,
        tenant_id,
        cloacina_api_types::HIGHEST_PRIORITY,
        event,
    )
    .await
}
