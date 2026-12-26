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

//! The fleet size of each tenant: the desired agent count (CLOACINA-T-0809,
//! COLLIERY-I-0126). A tenant provisions its own agents, up to the
//! `effective_limit` from CLOACINA-T-0808 (`agent_capacity_limits`). Only a platform
//! admin sets that limit.
//!
//! - `desired_count` is the agent count that the tenant asks for. The actuator
//!   (CLOACINA-T-0810) and the autoscaler (CLOACINA-T-0811) reconcile to it, and cut it to the
//!   limit.
//! - `provision` adds 1 while the count is under the effective limit (else
//!   409 "at capacity"). `deprovision` subtracts 1, down to 0.
//! - `actual_count` is the number of live agents (recent heartbeat) of the
//!   tenant in the roster in the database. It counts the full fleet, across
//!   each server replica (CLOACINA-T-0916).
//!
//! Authorization (NFR-004, applied by the authz table; the server does not
//! trust the client):
//! - `POST .../fleet/provision` / `.../fleet/deprovision` → **tenant admin**.
//!   A tenant manages its OWN fleet. A platform admin passes. The server
//!   refuses other tenants.
//! - `GET .../fleet` → **read in the tenant** (own tenant only).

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

// CLOACINA-T-1287: the DTO lives in the shared wire-contract crate so
// cloacina-client returns the same type.
pub use cloacina_api_types::FleetScaleInfo;
use cloacina_service_dal::ServiceDal;

/// Counts the live agents of `tenant_id` from the roster in the database,
/// filtered by recent heartbeats (CLOACINA-T-0916). The count covers the full
/// fleet, whatever replica each agent registered with.
async fn actual_count_for(state: &AppState, tenant_id: &str) -> Result<u32, ApiError> {
    let live = state.agent_registry.live_agents().await.map_err(|e| {
        warn!("agent roster read failed: {}", e);
        ApiError::internal("failed to read agent roster")
    })?;
    // CLOACINA-T-1021: this view is the pool `default` (the pool the desired
    // count and the limit are for). The pool routes show the other pools.
    Ok(live
        .iter()
        .filter(|r| r.tenant_id.as_deref() == Some(tenant_id))
        .filter(|r| {
            cloacina_api_types::agent_pool_of(&r.capabilities)
                == cloacina_api_types::DEFAULT_AGENT_POOL
        })
        .count() as u32)
}

/// Makes the full fleet view of a tenant: desired count, actual count,
/// effective limit and default.
async fn fleet_info(state: &AppState, tenant_id: &str) -> Result<FleetScaleInfo, ApiError> {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let default = state.default_max_agents;
    let desired_count = dal
        .agent_desired()
        .get_desired(tenant_id)
        .await
        .map_err(|e| {
            warn!("desired count lookup failed: {}", e);
            ApiError::internal("failed to read desired count")
        })?;
    let effective_limit = dal
        .agent_limits()
        .effective_limit(tenant_id, default)
        .await
        .map_err(|e| {
            warn!("effective limit lookup failed: {}", e);
            ApiError::internal("failed to read effective limit")
        })?;
    Ok(FleetScaleInfo {
        tenant_id: tenant_id.to_string(),
        desired_count,
        actual_count: actual_count_for(state, tenant_id).await?,
        effective_limit,
        default_max_agents: default,
    })
}

/// `GET /v1/tenants/{tenant_id}/fleet`: the fleet view of the tenant. A read in
/// the tenant: a caller can read only the fleet of its own tenant.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/fleet",
    summary = "Read the fleet size of a tenant",
    description = "The desired count, the live count and the limit.",
    tag = "fleet",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "The tenant's fleet-scaling view", body = FleetScaleInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_fleet(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    match fleet_info(&state, &tenant_id).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /v1/tenants/{tenant_id}/fleet/provision`: asks for one more agent.
/// Self-service for a tenant admin. Adds 1 to `desired_count` while the count
/// is under the effective limit, else 409 "at capacity".
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/fleet/provision",
    summary = "Add an agent to a tenant",
    description = "Raises the desired count by one. Refused when the count is at the limit.",
    tag = "fleet",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "Provisioned; returns the updated fleet view", body = FleetScaleInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "At capacity (desired count is at the effective limit). Codes: `at_capacity`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn provision(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    let info = match fleet_info(&state, &tenant_id).await {
        Ok(info) => info,
        Err(e) => return e.into_response(),
    };
    if info.desired_count >= info.effective_limit {
        return ApiError::new(
            StatusCode::CONFLICT,
            "at_capacity",
            "desired agent count is at the effective limit",
        )
        .into_response();
    }
    let dal = cloacina::dal::DAL::new(state.database.clone());
    if let Err(e) = dal
        .agent_desired()
        .set_desired(&tenant_id, info.desired_count + 1)
        .await
    {
        warn!("provision (set desired) failed: {}", e);
        return ApiError::internal("failed to provision agent").into_response();
    }
    audit_record::note(
        Some(&tenant_id),
        AuditEvent::ok(audit_record::actions::FLEET_PROVISION, tenant_id.as_str())
            .detail(serde_json::json!({ "desired_count": info.desired_count + 1 })),
    );
    match fleet_info(&state, &tenant_id).await {
        Ok(info) => (StatusCode::OK, Json(info)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /v1/tenants/{tenant_id}/fleet/deprovision`: releases one agent.
/// Self-service for a tenant admin. Subtracts 1 from `desired_count`, down to
/// 0.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/fleet/deprovision",
    summary = "Remove an agent from a tenant",
    description = "Lowers the desired count by one. It does not go below zero.",
    tag = "fleet",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "Deprovisioned; returns the updated fleet view", body = FleetScaleInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn deprovision(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    let info = match fleet_info(&state, &tenant_id).await {
        Ok(info) => info,
        Err(e) => return e.into_response(),
    };
    let dal = cloacina::dal::DAL::new(state.database.clone());
    if let Err(e) = dal
        .agent_desired()
        .set_desired(&tenant_id, info.desired_count.saturating_sub(1))
        .await
    {
        warn!("deprovision (set desired) failed: {}", e);
        return ApiError::internal("failed to deprovision agent").into_response();
    }
    audit_record::note(
        Some(&tenant_id),
        AuditEvent::ok(audit_record::actions::FLEET_DEPROVISION, tenant_id.as_str())
            .detail(serde_json::json!({ "desired_count": info.desired_count.saturating_sub(1) })),
    );
    match fleet_info(&state, &tenant_id).await {
        Ok(info) => (StatusCode::OK, Json(info)).into_response(),
        Err(e) => e.into_response(),
    }
}
