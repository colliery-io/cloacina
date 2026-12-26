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

//! Agent pools (CLOACINA-T-1021).
//!
//! The managed agents of a tenant are in pools. Each pool has its own agent
//! size and its own Deployment. These routes read and set the settings of a
//! pool: resource requests and limits, max concurrency, image, service account
//! and its annotations, extra egress rules. They also set the agent count of a
//! pool that is not `default`.
//!
//! Each tenant has the pool `default`. The autoscaler scales this pool. Its
//! max is the agent limit of the tenant (`/v1/tenants/{tenant_id}/limits`).
//! It is the pool of each task that names no pool. An operator can make and
//! size other pools. Such a pool runs a fixed number of agents, and gets the
//! tasks that name it (CLOACINA-T-1027).
//!
//! Authorization (the authz table applies it):
//! - `PUT` / `DELETE` → **platform admin only** (`platform + admin`), as for
//!   the agent limit.
//! - `GET` (one pool, or the list) → **read in the tenant**.
//!
//! The tenants file (CLOACINA-T-1516): [`guard::guard`] refuses `PUT` and
//! `DELETE` of a pool that the file declares. It also refuses `PUT` of a new
//! pool of a declared tenant. The answer is `409 declared_in_tenants_file`.
//!
//! The routes validate the settings here. Thus a value that Kubernetes refuses
//! is a `400` at the API, not a failed reconcile later.

use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::IntoResponse,
};
use tracing::warn;

use cloacina_api_types::{
    AgentPoolInfo, AgentPoolSettings, DEFAULT_AGENT_POOL, ListResponse, agent_pool_of,
};

use crate::AppState;
use crate::actuator::kubernetes::AgentResources;
use crate::actuator::settings;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::tenants_file::guard::{self, Write};
use cloacina_service_dal::ServiceDal;

/// The pools of a tenant, `default` first. `default` is always present.
async fn load_pools(
    state: &AppState,
    tenant_id: &str,
) -> Result<Vec<(String, AgentPoolSettings)>, ApiError> {
    settings::load_pools(&state.database, tenant_id)
        .await
        .map_err(|e| {
            warn!(tenant = %tenant_id, "agent pools read failed: {}", e);
            ApiError::internal("failed to read agent pools")
        })
}

/// The live agents of the tenant, counted by pool.
async fn live_by_pool(
    state: &AppState,
    tenant_id: &str,
) -> Result<std::collections::HashMap<String, u32>, ApiError> {
    let live = state.agent_registry.live_agents().await.map_err(|e| {
        warn!("agent roster read failed: {}", e);
        ApiError::internal("failed to read agent roster")
    })?;
    let mut counts = std::collections::HashMap::new();
    for agent in live
        .iter()
        .filter(|a| a.tenant_id.as_deref() == Some(tenant_id))
    {
        *counts
            .entry(agent_pool_of(&agent.capabilities).to_string())
            .or_insert(0) += 1;
    }
    Ok(counts)
}

/// The desired agent count of the pool `default`: the desired count of the
/// tenant.
async fn default_desired(state: &AppState, tenant_id: &str) -> Result<u32, ApiError> {
    cloacina::dal::DAL::new(state.database.clone())
        .agent_desired()
        .get_desired(tenant_id)
        .await
        .map_err(|e| {
            warn!("desired count lookup failed: {}", e);
            ApiError::internal("failed to read desired count")
        })
}

/// Makes the view of each pool in `pools`.
async fn pool_infos(
    state: &AppState,
    tenant_id: &str,
    pools: Vec<(String, AgentPoolSettings)>,
) -> Result<Vec<AgentPoolInfo>, ApiError> {
    let live = live_by_pool(state, tenant_id).await?;
    let default_desired = default_desired(state, tenant_id).await?;
    // CLOACINA-T-1029: the counts the autoscaler stored for the other pools.
    let stored: std::collections::HashMap<String, u32> =
        cloacina::dal::DAL::new(state.database.clone())
            .agent_pool_scale()
            .list_all()
            .await
            .map_err(|e| {
                warn!("pool counts read failed: {}", e);
                ApiError::internal("failed to read pool counts")
            })?
            .into_iter()
            .filter(|s| s.tenant_id == tenant_id)
            .filter_map(|s| s.desired_count.map(|d| (s.pool, d)))
            .collect();
    let declarations = guard::declaration_rows(state).await?;
    let mut infos = Vec::with_capacity(pools.len());
    for (pool, settings) in pools {
        let managed_by = guard::managed_by(&declarations, tenant_id, Some(&pool));
        let problems = pool_problems(state, tenant_id, &pool).await;
        infos.push(AgentPoolInfo {
            tenant_id: tenant_id.to_string(),
            desired_agents: if pool == DEFAULT_AGENT_POOL {
                default_desired
            } else {
                settings::pool_agent_count(&settings, stored.get(&pool).copied())
            },
            live_agents: live.get(&pool).copied().unwrap_or(0),
            pool,
            settings: settings.into(),
            problems,
            managed_by,
        });
    }
    Ok(infos)
}

/// The problems of one pool, read now from the actuator (CLOACINA-T-1511).
/// Each replica reads the cluster itself, so the answer does not depend on
/// the replica that led the last fleet tick. A failed read gives none and a
/// warning: the pool view stays available.
async fn pool_problems(state: &AppState, tenant_id: &str, pool: &str) -> Vec<String> {
    state
        .fleet_actuator
        .pool_problems(tenant_id, pool)
        .await
        .unwrap_or_else(|e| {
            warn!(tenant = %tenant_id, pool = %pool, error = %e, "agent pool problems read failed");
            Vec::new()
        })
}

/// The view of one pool, or a `404` when the tenant has no such pool.
async fn pool_info(
    state: &AppState,
    tenant_id: &str,
    pool: &str,
) -> Result<AgentPoolInfo, ApiError> {
    let pools = load_pools(state, tenant_id).await?;
    let one: Vec<_> = pools.into_iter().filter(|(name, _)| name == pool).collect();
    pool_infos(state, tenant_id, one)
        .await?
        .pop()
        .ok_or_else(|| pool_not_found(pool))
}

fn pool_not_found(pool: &str) -> ApiError {
    ApiError::not_found(
        "pool_not_found",
        format!("the tenant has no agent pool '{pool}'"),
    )
}

/// Two pools of one tenant that name the same ServiceAccount must give it the
/// same annotations. The actuator writes the ServiceAccount once per pool.
/// Two sets of annotations then overwrite each other on each reconcile.
/// Returns the reason when the `settings` of `pool` do not agree with another
/// pool.
pub(crate) fn service_account_conflict(
    pools: &[(String, AgentPoolSettings)],
    pool: &str,
    settings: &AgentPoolSettings,
) -> Option<String> {
    let name = settings.service_account_name.as_deref()?;
    pools
        .iter()
        .filter(|(other, _)| other != pool)
        .find(|(_, other)| {
            other.service_account_name.as_deref() == Some(name)
                && other.service_account_annotations != settings.service_account_annotations
        })
        .map(|(other, _)| {
            format!(
                "service_account_annotations: the pool '{other}' names the service account \
                 '{name}' with other annotations; give both pools the same annotations or \
                 another service account"
            )
        })
}

/// Why the server cannot remove a pool now, if it cannot: the pool still has
/// agents. The rule is to refuse while the pool has agents, not to drain it.
/// Set its `max_agents` to 0, wait until no agent of it is alive, then remove
/// it.
fn removal_blocker(pool: &str, settings: &AgentPoolSettings, live_agents: u32) -> Option<String> {
    // CLOACINA-T-1029: an autoscaled pool can start agents up to its max.
    let wanted = settings.max_agents.unwrap_or(0);
    if wanted > 0 {
        return Some(format!(
            "the pool '{pool}' may run up to {wanted} agents; set max_agents to 0 first"
        ));
    }
    if live_agents > 0 {
        return Some(format!(
            "the pool '{pool}' still has {live_agents} live agents; try again when they have \
             stopped"
        ));
    }
    None
}

/// `GET /v1/tenants/{tenant_id}/pools`: the agent pools of the tenant. The
/// list always includes `default`. A read in the tenant.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/pools",
    summary = "List the agent pools of a tenant",
    description = "Always includes `default`.",
    tag = "fleet",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "The tenant's agent pools, `default` first", body = ListResponse<AgentPoolInfo>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_pools(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    let result = async {
        let pools = load_pools(&state, &tenant_id).await?;
        pool_infos(&state, &tenant_id, pools).await
    }
    .await;
    match result {
        Ok(infos) => Json(ListResponse::new(infos)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `GET /v1/tenants/{tenant_id}/pools/{pool}`: one agent pool. A read in the
/// tenant.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/pools/{pool}",
    summary = "Read an agent pool",
    description = "The settings and the size of one agent pool.",
    tag = "fleet",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("pool" = String, Path, description = "Pool name; every tenant has `default`"),
    ),
    responses(
        (status = 200, description = "The pool", body = AgentPoolInfo),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The tenant has no such pool. Codes: `pool_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_pool(
    State(state): State<AppState>,
    Path((tenant_id, pool)): Path<(String, String)>,
) -> impl IntoResponse {
    match pool_info(&state, &tenant_id, &pool).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `PUT /v1/tenants/{tenant_id}/pools/{pool}`: makes a pool, or replaces all
/// its settings. Platform admin only. The actuator applies the settings on its
/// next reconcile. A changed setting rolls the agents of the pool.
#[utoipa::path(
    put,
    path = "/v1/tenants/{tenant_id}/pools/{pool}",
    summary = "Create or replace an agent pool",
    description = "Sets the settings of the pool as a whole. The actuator applies them on its next pass; a changed setting rolls the agents of the pool.",
    tag = "fleet",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("pool" = String, Path, description = "Pool name: lowercase letters, digits and `-`, 40 characters at most"),
    ),
    request_body = AgentPoolSettings,
    responses(
        (status = 200, description = "Settings stored; returns the pool", body = AgentPoolInfo),
        (status = 400, description = "A setting or the pool name is not valid. Codes: `invalid_pool_settings`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The tenants file declares the pool, or the tenant and the pool is new. Platform admins are refused too. Codes: `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn put_pool(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, pool)): Path<(String, String)>,
    body: Result<Json<AgentPoolSettings>, JsonRejection>,
) -> impl IntoResponse {
    let result = async {
        guard::guard(
            &state,
            Write::SetPool {
                tenant: &tenant_id,
                pool: &pool,
            },
        )
        .await?;
        let body = pool_settings_request(body)?;
        settings::validate(&pool, &body, &AgentResources::from_env())
            .map_err(|e| ApiError::bad_request("invalid_pool_settings", e))?;
        let pools = load_pools(&state, &tenant_id).await?;
        if let Some(conflict) = service_account_conflict(&pools, &pool, &body) {
            return Err(ApiError::bad_request("invalid_pool_settings", conflict));
        }

        store_pool(&state.database, &tenant_id, &pool, &body)
            .await
            .map_err(|e| {
                warn!("set agent pool failed: {}", e);
                ApiError::internal("failed to store agent pool")
            })?;
        // The names of the settings that were given, not their values.
        let given: Vec<String> = serde_json::to_value(&body)
            .ok()
            .and_then(|v| v.as_object().map(|o| o.keys().cloned().collect()))
            .unwrap_or_default();
        audit_record::note(
            Some(&tenant_id),
            AuditEvent::ok(audit_record::actions::POOL_SET, pool.as_str())
                .detail(serde_json::json!({ "settings": given })),
        );
        pool_info(&state, &tenant_id, &pool).await
    }
    .await;
    match result {
        Ok(info) => (StatusCode::OK, Json(info)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// Store the settings of one pool, as checked. `default` with no settings
/// needs no row: the function deletes its row, and the pool runs on the
/// server-wide defaults. The pool route and the tenants file apply (CLOACINA-T-1515)
/// write a pool with it.
pub(crate) async fn store_pool(
    database: &cloacina::database::Database,
    tenant_id: &str,
    pool: &str,
    settings: &AgentPoolSettings,
) -> Result<(), String> {
    let dal = cloacina::dal::DAL::new(database.clone());
    if pool == DEFAULT_AGENT_POOL && *settings == AgentPoolSettings::default() {
        return dal
            .agent_pools()
            .delete(tenant_id, pool)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string());
    }
    let text = serde_json::to_string(settings)
        .map_err(|e| format!("agent pool settings do not serialize: {e}"))?;
    dal.agent_pools()
        .set(tenant_id, pool, &text)
        .await
        .map_err(|e| e.to_string())
}

/// The settings of a `PUT`, or a 400 that says what is wrong with the body.
/// The server refuses an unknown field here (CLOACINA-T-1149): a misspelt
/// setting must not disappear in silence. A body over the limit gets
/// `413 body_too_large` (CLOACINA-T-1240).
fn pool_settings_request(
    body: Result<Json<AgentPoolSettings>, JsonRejection>,
) -> Result<AgentPoolSettings, ApiError> {
    match body {
        Ok(Json(body)) => Ok(body),
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            Err(crate::routes::json_body::body_error(&rejection))
        }
        Err(rejection) => Err(ApiError::bad_request(
            "invalid_pool_settings",
            rejection.body_text(),
        )),
    }
}

/// `DELETE /v1/tenants/{tenant_id}/pools/{pool}`: removes a pool. Platform
/// admin only.
///
/// The server removes a pool only when it has no agents: its `max_agents` is 0
/// and no agent of it is alive (`409` otherwise). Then the server deletes its
/// Deployment, its NetworkPolicy and its row. For `default`, the call clears
/// the settings of the pool (back to the server-wide defaults). The pool
/// itself stays.
#[utoipa::path(
    delete,
    path = "/v1/tenants/{tenant_id}/pools/{pool}",
    summary = "Delete an agent pool",
    description = "Refused while the pool has agents.",
    tag = "fleet",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("pool" = String, Path, description = "Pool name"),
    ),
    responses(
        (status = 204, description = "Pool removed (for `default`: settings cleared)"),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The tenant has no such pool. Codes: `pool_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The pool still has agents, or the tenants file declares the pool (platform admins are refused too). Codes: `pool_has_agents`, `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn delete_pool(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, pool)): Path<(String, String)>,
) -> impl IntoResponse {
    let result = async {
        guard::guard(
            &state,
            Write::DeletePool {
                tenant: &tenant_id,
                pool: &pool,
            },
        )
        .await?;
        let dal = cloacina::dal::DAL::new(state.database.clone());
        let delete_row = || async {
            dal.agent_pools()
                .delete(&tenant_id, &pool)
                .await
                .map_err(|e| {
                    warn!("delete agent pool failed: {}", e);
                    ApiError::internal("failed to remove agent pool")
                })
        };
        let audit = || async {
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(audit_record::actions::POOL_DELETE, pool.as_str()),
            );
        };
        if pool == DEFAULT_AGENT_POOL {
            delete_row().await?;
            audit().await;
            return Ok(());
        }

        let info = pool_info(&state, &tenant_id, &pool).await?;
        let stored = AgentPoolSettings::from(info.settings);
        if let Some(why) = removal_blocker(&pool, &stored, info.live_agents) {
            return Err(ApiError::conflict("pool_has_agents", why));
        }
        // Objects first, row last: if the actuator fails the pool stays listed
        // and the call can be repeated.
        state
            .fleet_actuator
            .remove_pool(&tenant_id, &pool)
            .await
            .map_err(|e| {
                warn!(tenant = %tenant_id, pool = %pool, "remove pool failed: {}", e);
                ApiError::internal("failed to remove the pool's agents")
            })?;
        // CLOACINA-T-1029: the autoscaler's state of the pool.
        dal.agent_pool_scale()
            .delete_pool(&tenant_id, &pool)
            .await
            .map_err(|e| {
                warn!("delete pool state failed: {}", e);
                ApiError::internal("failed to remove agent pool")
            })?;
        delete_row().await?;
        audit().await;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn with_sa(name: &str, annotation: Option<&str>) -> AgentPoolSettings {
        let mut annotations = BTreeMap::new();
        if let Some(v) = annotation {
            annotations.insert("example.com/role".to_string(), v.to_string());
        }
        AgentPoolSettings {
            service_account_name: Some(name.to_string()),
            service_account_annotations: annotations,
            ..Default::default()
        }
    }

    #[test]
    fn pools_can_share_a_service_account_with_the_same_annotations() {
        let pools = vec![
            ("default".to_string(), AgentPoolSettings::default()),
            ("big".to_string(), with_sa("team-data", Some("a"))),
        ];
        // Same name, same annotations: fine.
        assert!(
            service_account_conflict(&pools, "small", &with_sa("team-data", Some("a"))).is_none()
        );
        // Another name: fine.
        assert!(
            service_account_conflict(&pools, "small", &with_sa("team-other", Some("b"))).is_none()
        );
        // No service account: fine.
        assert!(service_account_conflict(&pools, "small", &AgentPoolSettings::default()).is_none());
        // A pool does not conflict with its own stored settings.
        assert!(
            service_account_conflict(&pools, "big", &with_sa("team-data", Some("b"))).is_none()
        );
    }

    #[test]
    fn pools_cannot_give_one_service_account_two_sets_of_annotations() {
        let pools = vec![("big".to_string(), with_sa("team-data", Some("a")))];
        let why = service_account_conflict(&pools, "small", &with_sa("team-data", Some("b")))
            .expect("conflict");
        assert!(why.contains("'big'"), "{why}");
        assert!(service_account_conflict(&pools, "small", &with_sa("team-data", None)).is_some());
    }

    #[test]
    fn a_pool_is_removed_only_when_it_has_no_agents() {
        let sized = |n: u32| AgentPoolSettings {
            max_agents: Some(n),
            ..Default::default()
        };
        // Still set to run agents.
        assert!(
            removal_blocker("big", &sized(2), 0)
                .unwrap()
                .contains("set max_agents to 0")
        );
        // Set to 0 but agents are still alive (the scale-down has not finished).
        assert!(
            removal_blocker("big", &sized(0), 1)
                .unwrap()
                .contains("still has 1 live agents")
        );
        // Set to 0 and none alive.
        assert!(removal_blocker("big", &sized(0), 0).is_none());
    }

    /// The status that the `PUT` body extraction gives for `body`, through a
    /// router that reads the body as `put_pool` does.
    async fn put_body_status(body: &str) -> StatusCode {
        use tower::ServiceExt;
        let app = axum::Router::new().route(
            "/",
            axum::routing::put(
                |body: Result<Json<AgentPoolSettings>, JsonRejection>| async move {
                    match pool_settings_request(body) {
                        Ok(_) => StatusCode::OK.into_response(),
                        Err(e) => e.into_response(),
                    }
                },
            ),
        );
        let req = axum::http::Request::builder()
            .method("PUT")
            .uri("/")
            .header("Content-Type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        app.oneshot(req).await.unwrap().status()
    }

    /// CLOACINA-T-1149: a `PUT` with an unknown field gets 400, at each level of
    /// the settings.
    #[tokio::test]
    async fn a_pool_request_with_an_unknown_field_is_a_400() {
        assert_eq!(put_body_status(r#"{"max_agents":0}"#).await, StatusCode::OK);
        assert_eq!(
            put_body_status(r#"{"memory_limt":"2Gi"}"#).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            put_body_status(r#"{"extra_egress":[{"cidr":"198.51.100.0/24","new":1}]}"#).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            put_body_status(
                r#"{"extra_egress":[{"cidr":"198.51.100.0/24","ports":[{"port":443,"new":1}]}]}"#
            )
            .await,
            StatusCode::BAD_REQUEST
        );
    }
}
