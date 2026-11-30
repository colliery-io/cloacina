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

//! Per-tenant fleet scaling — desired-count provisioning (CLOACI-T-0809,
//! CLOACI-I-0127). Tenant self-service provisioning, bounded by the god-set
//! `effective_limit` from T-0808 (`agent_capacity_limits`):
//!
//! - `desired_count` is the tenant's requested agent count (the operational
//!   target the actuator (T-0810) and autoscaler (T-0811) reconcile/clamp to).
//! - `provision` is `+1` while under the effective limit (else 409 "at
//!   capacity"); `deprovision` is `−1` with a floor of 0.
//! - `actual_count` is the number of agents currently live (heartbeat-recent)
//!   for the tenant in the DB-backed roster — fleet-wide across every server
//!   replica (CLOACI-T-0916).
//!
//! AuthZ (NFR-004, enforced by the authz table — no client-only trust):
//! - `POST .../fleet/provision` / `.../fleet/deprovision` → **tenant-admin**
//!   (a tenant self-services its OWN fleet; god bypasses; cross-tenant denied).
//! - `GET .../fleet` → **tenant-scoped read** (own tenant only).

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::Serialize;
use tracing::warn;
use utoipa::ToSchema;

use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;

/// A tenant's fleet-scaling view: requested count, live count, and the ceiling.
#[derive(Debug, Serialize, ToSchema)]
pub struct FleetScaleInfo {
    pub tenant_id: String,
    /// The tenant's requested agent count (self-service provisioning target).
    pub desired_count: u32,
    /// Agents currently live (heartbeat-recent) for this tenant, read from the
    /// DB-backed roster — the WHOLE fleet, regardless of which server replica
    /// each agent registered against.
    pub actual_count: u32,
    /// The hard ceiling provisioning clamps to: the per-tenant override if set,
    /// else the platform default.
    pub effective_limit: u32,
    /// Platform-wide default (`CLOACINA_DEFAULT_MAX_AGENTS`).
    pub default_max_agents: u32,
}

/// Count the live agents for `tenant_id` from the DB-backed roster
/// (heartbeat-recency-filtered, CLOACI-T-0916) — a fleet-wide count no matter
/// which replica each agent registered against.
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

/// Resolve the full fleet-scaling view for a tenant (desired + actual +
/// effective limit + default).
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

/// `GET /v1/tenants/{tenant_id}/fleet` — the tenant's fleet-scaling view.
/// Tenant-scoped: a caller may read only its own tenant's fleet.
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

/// `POST /v1/tenants/{tenant_id}/fleet/provision` — request one more agent.
/// Tenant self-service (tenant-admin); increments `desired_count` by 1 while
/// under the effective limit, else 409 "at capacity".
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

/// `POST /v1/tenants/{tenant_id}/fleet/deprovision` — release one agent.
/// Tenant self-service (tenant-admin); decrements `desired_count` by 1 with a
/// floor of 0.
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
