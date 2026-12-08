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

//! The build status of the compiler (COLLIERY-I-0123 / WS-0b).
//!
//! The server shares the database with the compiler. The compiler writes
//! `build_status` and a build-claim heartbeat onto `workflow_packages`. Thus
//! this route reads the same rows as the compiler's own `/v1/status`. It needs
//! no HTTP call and no compiler URL setting.

use axum::extract::State;
use axum::response::IntoResponse;
use axum::{Extension, Json};

use cloacina_api_types::CompilerStatus;

use crate::AppState;
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;

/// `GET /v1/compiler/status`: the build status (admin only).
#[utoipa::path(
    get,
    path = "/v1/compiler/status",
    summary = "Build pipeline status",
    description = "The number of packages waiting and building, the time since the compiler last claimed a build, and the times of the last successful and failed builds.",
    tag = "compiler",
    responses(
        (status = 200, description = "Build-pipeline status", body = CompilerStatus),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn compiler_status(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    match cloacina::registry::workflow_registry::build_queue_stats(&state.database).await {
        Ok(s) => {
            let seconds_since_heartbeat = s
                .heartbeat_at
                .map(|h| (chrono::Utc::now() - h).num_seconds().max(0) as u64);
            let status = if s.building > 0 {
                "building"
            } else if s.pending > 0 {
                "backlogged"
            } else {
                "idle"
            };
            Json(CompilerStatus {
                status: status.to_string(),
                pending: s.pending,
                building: s.building,
                seconds_since_heartbeat,
                last_success_at: s.last_success_at.map(|t| t.to_rfc3339()),
                last_failure_at: s.last_failure_at.map(|t| t.to_rfc3339()),
            })
            .into_response()
        }
        Err(e) => ApiError::internal_logged("compiler status failed", &e).into_response(),
    }
}
