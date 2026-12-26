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

//! The settings of a tenant (CLOACINA-T-1372): `GET` and
//! `PATCH /v1/tenants/{tenant_id}/settings`.
//!
//! Authorization (the authorization table): `settings.manage`. The role
//! `admin` of the tenant and the platform admin flag hold it.
//!
//! - `refuse_dirty_packages`: the upload of the tenant refuses a package whose
//!   `[metadata] source` has `dirty = true` (`400 dirty_package`). Default
//!   false.

use axum::{
    Extension, Json,
    extract::{Path, State},
    response::IntoResponse,
};
use tracing::warn;

use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::json_body::ApiJson;
use crate::tenants_file::guard::{self, Write};

pub use cloacina_api_types::{TenantSettingsInfo, UpdateTenantSettingsRequest};
use cloacina_service_dal::ServiceDal;

/// The settings of `tenant_id`: its row, or the defaults.
async fn settings_info(state: &AppState, tenant_id: &str) -> Result<TenantSettingsInfo, ApiError> {
    let settings = cloacina::dal::DAL::new(state.database.clone())
        .tenant_settings()
        .get(tenant_id)
        .await
        .map_err(|e| {
            warn!("tenant settings lookup failed: {}", e);
            ApiError::internal("failed to read the tenant settings")
        })?;
    Ok(TenantSettingsInfo {
        tenant_id: tenant_id.to_string(),
        refuse_dirty_packages: settings.refuse_dirty_packages,
    })
}

/// Whether the upload of `tenant_id` refuses a dirty package. The upload calls
/// it. When the read fails, the server refuses the upload.
///
/// # Errors
///
/// Returns `ApiError` 500 when the read of the tenant settings fails.
pub async fn refuses_dirty_packages(state: &AppState, tenant_id: &str) -> Result<bool, ApiError> {
    settings_info(state, tenant_id)
        .await
        .map(|s| s.refuse_dirty_packages)
}

/// `GET /v1/tenants/{tenant_id}/settings`.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/settings",
    summary = "Read the settings of a tenant",
    description = "The settings of the tenant. A setting that was never set has its default.",
    tag = "tenants",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "The settings of the tenant", body = TenantSettingsInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_tenant_settings(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    match settings_info(&state, &tenant_id).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `PATCH /v1/tenants/{tenant_id}/settings`: sets the settings that the body
/// gives. The other settings keep their value.
#[utoipa::path(
    patch,
    path = "/v1/tenants/{tenant_id}/settings",
    summary = "Set the settings of a tenant",
    description = "Sets each setting that the body gives. A setting that the body does not give keeps its value.",
    tag = "tenants",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    request_body = UpdateTenantSettingsRequest,
    responses(
        (status = 200, description = "Settings stored; returns the settings of the tenant", body = TenantSettingsInfo),
        (status = 400, description = "The body is not valid JSON, or has a field that is not a setting. Codes: `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The tenants file declares the tenant. Platform admins are refused too. Codes: `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn update_tenant_settings(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
    ApiJson(body): ApiJson<UpdateTenantSettingsRequest>,
) -> impl IntoResponse {
    if let Err(e) = guard::guard(&state, Write::Tenant(&tenant_id)).await {
        return e.into_response();
    }
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let mut changed = serde_json::Map::new();
    if let Some(refuse) = body.refuse_dirty_packages {
        if let Err(e) = dal
            .tenant_settings()
            .set_refuse_dirty_packages(&tenant_id, refuse)
            .await
        {
            warn!("set tenant settings failed: {}", e);
            return ApiError::internal("failed to set the tenant settings").into_response();
        }
        changed.insert("refuse_dirty_packages".to_string(), refuse.into());
    }
    audit_record::note(
        Some(&tenant_id),
        AuditEvent::ok(audit_record::actions::SETTINGS_SET, tenant_id.as_str())
            .detail(serde_json::Value::Object(changed)),
    );
    match settings_info(&state, &tenant_id).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => e.into_response(),
    }
}
