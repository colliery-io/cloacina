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

use cloacina::registry::workflow_registry::{BuildQueueStats, build_queue_stats};
use cloacina_api_types::{CompilerStatus, CompilerTenantQueue};

use crate::AppState;
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;

/// `GET /v1/compiler/status`: the build status (admin only).
#[utoipa::path(
    get,
    path = "/v1/compiler/status",
    summary = "Build pipeline status",
    description = "The number of packages of all tenants that wait and build, the tenants that have them, the time since a compiler last claimed a build, and the times of the last successful and failed builds.",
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
    match all_build_queues(&state).await {
        Ok(queues) => Json(status_of(queues, chrono::Utc::now())).into_response(),
        Err(e) => ApiError::internal_logged("compiler status failed", &e).into_response(),
    }
}

/// The build queue of `public` and of each tenant schema (CLOACINA-T-1612).
/// A compiler builds the packages of one schema, so the queue of the admin
/// database alone is the queue of `public`. The result has no entry for a
/// tenant schema when the read of its queue fails.
async fn all_build_queues(state: &AppState) -> Result<Vec<(String, BuildQueueStats)>, String> {
    let public = build_queue_stats(&state.database)
        .await
        .map_err(|e| e.to_string())?;
    let schemas = cloacina::database::DatabaseAdmin::new(state.database.clone())
        .list_migrated_tenant_schemas()
        .await
        .map_err(|e| e.to_string())?;
    let mut queues = vec![("public".to_string(), public)];
    for tenant in schemas {
        let read = async {
            let database = state
                .tenant_databases
                .resolve(&tenant, &state.database)
                .await
                .map_err(|e| e.to_string())?;
            build_queue_stats(&database)
                .await
                .map_err(|e| e.to_string())
        };
        match read.await {
            Ok(stats) => queues.push((tenant, stats)),
            Err(e) => {
                tracing::warn!(
                    tenant = %tenant,
                    error = %e,
                    "compiler status: could not read the build queue of the tenant"
                );
            }
        }
    }
    Ok(queues)
}

/// The status of all queues: the counts added, the newest of each time, and
/// the tenants with a package that waits or builds.
fn status_of(
    queues: Vec<(String, BuildQueueStats)>,
    now: chrono::DateTime<chrono::Utc>,
) -> CompilerStatus {
    let pending = queues.iter().map(|(_, s)| s.pending).sum();
    let building = queues.iter().map(|(_, s)| s.building).sum();
    let status = if building > 0 {
        "building"
    } else if pending > 0 {
        "backlogged"
    } else {
        "idle"
    };
    let heartbeat_at = queues.iter().filter_map(|(_, s)| s.heartbeat_at).max();
    CompilerStatus {
        status: status.to_string(),
        pending,
        building,
        seconds_since_heartbeat: heartbeat_at.map(|h| (now - h).num_seconds().max(0) as u64),
        last_success_at: queues
            .iter()
            .filter_map(|(_, s)| s.last_success_at)
            .max()
            .map(|t| t.to_rfc3339()),
        last_failure_at: queues
            .iter()
            .filter_map(|(_, s)| s.last_failure_at)
            .max()
            .map(|t| t.to_rfc3339()),
        tenants: queues
            .into_iter()
            .filter(|(_, s)| s.pending > 0 || s.building > 0)
            .map(|(tenant, s)| CompilerTenantQueue {
                tenant,
                pending: s.pending,
                building: s.building,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(pending: u64, building: u64, success_hour: Option<u32>) -> BuildQueueStats {
        BuildQueueStats {
            pending,
            building,
            undescribed: 0,
            interface_due: 0,
            last_success_at: success_hour.map(at),
            last_failure_at: None,
            heartbeat_at: None,
        }
    }

    fn at(hour: u32) -> chrono::DateTime<chrono::Utc> {
        use chrono::TimeZone;
        chrono::Utc
            .with_ymd_and_hms(2026, 1, 1, hour, 0, 0)
            .unwrap()
    }

    /// CLOACINA-T-1612: a package of a tenant that waits is in the counts,
    /// with the name of its tenant.
    #[test]
    fn the_status_counts_the_queue_of_each_tenant() {
        let status = status_of(
            vec![
                ("public".to_string(), queue(0, 0, Some(1))),
                ("acme".to_string(), queue(2, 0, Some(3))),
                ("globex".to_string(), queue(1, 0, None)),
            ],
            at(5),
        );
        assert_eq!(status.status, "backlogged");
        assert_eq!(status.pending, 3);
        assert_eq!(status.building, 0);
        assert_eq!(status.last_success_at, Some(at(3).to_rfc3339()));
        assert_eq!(
            status.tenants,
            vec![
                CompilerTenantQueue {
                    tenant: "acme".to_string(),
                    pending: 2,
                    building: 0
                },
                CompilerTenantQueue {
                    tenant: "globex".to_string(),
                    pending: 1,
                    building: 0
                },
            ]
        );

        let idle = status_of(vec![("public".to_string(), queue(0, 0, None))], at(5));
        assert_eq!(idle.status, "idle");
        assert!(idle.tenants.is_empty());
    }
}
