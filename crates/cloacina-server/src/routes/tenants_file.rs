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

//! `GET /v1/tenants-file` (CLOACINA-T-1515): the state of the tenants file
//! and what it declares.
//!
//! AuthZ (the authorization table): platform admin, as `GET /v1/tenants`.

use axum::{Json, extract::State, response::IntoResponse};
use tracing::warn;

use cloacina_api_types::TenantsFileStatus;
use cloacina_service_dal::tenant_declarations::TenantsFileState;

use crate::AppState;
use crate::routes::error::ApiError;
use crate::tenants_file::{reconcile, watch};
use cloacina_service_dal::ServiceDal;

/// The `outcome` of the status, from the stored state of the file.
pub(crate) fn outcome_of(state: Option<&TenantsFileState>) -> &'static str {
    let Some(s) = state else {
        return "none";
    };
    match (&s.errors, &s.errors_digest, &s.applied_digest) {
        (Some(_), Some(errors), Some(applied)) if errors == applied => "failed",
        (Some(_), _, _) => "refused",
        (None, _, Some(_)) => "applied",
        (None, _, None) => "none",
    }
}

/// `GET /v1/tenants-file`.
#[utoipa::path(
    get,
    path = "/v1/tenants-file",
    summary = "Read the state of the tenants file",
    description = "The digest and the time of the last applied tenants file, the errors of a refused file or of the tenants that failed, and each tenant and pool that a file declares or declared.",
    tag = "tenants",
    responses(
        (status = 200, description = "The state of the tenants file", body = TenantsFileStatus),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_tenants_file(State(state): State<AppState>) -> impl IntoResponse {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let file_state = match dal.tenant_declarations().file_state().await {
        Ok(s) => s,
        Err(e) => {
            warn!(error = %e, "tenants file state read failed");
            return ApiError::internal("failed to read the tenants file state").into_response();
        }
    };
    let declarations = match reconcile::declarations(&state).await {
        Ok(d) => d,
        Err(e) => {
            warn!(error = %e, "tenant declarations read failed");
            return ApiError::internal("failed to read the tenant declarations").into_response();
        }
    };
    let config = watch::configured();
    let outcome = outcome_of(file_state.as_ref()).to_string();
    let file_state = file_state.unwrap_or(TenantsFileState {
        applied_digest: None,
        applied_at: None,
        errors: None,
        errors_digest: None,
        updated_at: chrono::Utc::now(),
    });
    Json(TenantsFileStatus {
        configured: config.is_some(),
        path: config.map(|c| c.path.display().to_string()),
        poll_seconds: config.map(|c| c.poll.as_secs()),
        last_read_digest: watch::last_read_digest(),
        applied_digest: file_state.applied_digest,
        applied_at: file_state.applied_at.map(|t| t.to_rfc3339()),
        outcome,
        errors: file_state.errors.unwrap_or_default(),
        errors_digest: file_state.errors_digest,
        declarations,
    })
    .into_response()
}
