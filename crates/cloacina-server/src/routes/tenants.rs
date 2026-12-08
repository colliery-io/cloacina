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

//! The tenant management endpoints.
//!
//! A REST surface on `DatabaseAdmin` (create_tenant, remove_tenant). Each
//! tenant is a separate Postgres schema.

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use tracing::{info, warn};

use cloacina::database::{AdminError, DatabaseAdmin, TenantConfig};
use cloacina::security::audit;
use cloacina_api_types::{
    CreateTenantRequest, ListResponse, TenantCreatedResponse, TenantRemovedResponse, TenantSummary,
};
use std::time::Instant;

use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::json_body::ApiJson;

/// CLOACINA-T-0812: computes the first `desired_count` that the server provisions
/// for a new tenant. The operator sets `initial_agents`
/// (`CLOACINA_INITIAL_AGENTS`, default 1). The function cuts it to the platform
/// default ceiling (`default_max_agents`). Thus a new tenant never starts above
/// its limit. `0` (in either setting) turns the automatic provision off. The
/// caller then does not write the desired count.
pub(crate) fn initial_desired_count(initial_agents: u32, default_max_agents: u32) -> u32 {
    initial_agents.min(default_max_agents)
}

/// The answer to a failed tenant create or remove (CLOACINA-T-1035).
///
/// - the tenant exists: 409 `tenant_exists`, with a message that names it;
/// - the name fails validation: 400 with `invalid_code` and the validation
///   text (it describes the name, it is not database text);
/// - each other error (SQL, pool, migration): 500 with a fixed text. The
///   server logs the cause and never sends it.
pub(crate) fn admin_error_response(
    tenant: &str,
    invalid_code: &'static str,
    what: &str,
    e: &AdminError,
) -> ApiError {
    match e {
        AdminError::TenantExists { .. } => ApiError::conflict(
            "tenant_exists",
            format!("tenant '{}' already exists", tenant),
        ),
        AdminError::InvalidSchema(_)
        | AdminError::InvalidUsername(_)
        | AdminError::InvalidConfig { .. } => ApiError::bad_request(invalid_code, e.to_string()),
        AdminError::Database(_) | AdminError::Pool(_) | AdminError::SqlExecution { .. } => {
            ApiError::internal_logged(what, e)
        }
    }
}

/// The 409 for a tenant name whose Kubernetes namespace is the namespace of a
/// tenant of another name (CLOACINA-T-1070). `None` when the namespace is
/// free.
pub(crate) fn namespace_conflict(tenant: &str, existing: &[String]) -> Option<ApiError> {
    use crate::actuator::kubernetes::{namespace_holder, tenant_namespace};
    let other = namespace_holder(tenant, existing.iter().map(String::as_str))?;
    Some(ApiError::conflict(
        "tenant_namespace_taken",
        format!(
            "tenant '{tenant}' would share the Kubernetes namespace '{}' with tenant '{other}'; \
             choose a name that differs in letters or digits",
            tenant_namespace(tenant)
        ),
    ))
}

/// POST /tenants: makes a tenant (Postgres schema, user and migrations).
/// Admin only: only `is_admin` keys can make tenants.
#[utoipa::path(
    post,
    path = "/v1/tenants",
    summary = "Create a tenant",
    description = "Creates the database schema, the database user and the tables of a new tenant.",
    tag = "tenants",
    request_body = CreateTenantRequest,
    responses(
        (status = 201, description = "Tenant created (credentials intentionally excluded)", body = TenantCreatedResponse),
        (status = 400, description = "Invalid tenant name. Codes: `tenant_creation_failed`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "A tenant of this name exists, or a tenant of another name has its Kubernetes namespace. Codes: `tenant_exists`, `tenant_namespace_taken`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn create_tenant(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    ApiJson(body): ApiJson<CreateTenantRequest>,
) -> impl IntoResponse {
    let admin = DatabaseAdmin::new(state.database.clone());

    // CLOACINA-T-1070: a name whose Kubernetes namespace is another tenant's
    // is refused, so two tenants never share a namespace, its agent-key
    // Secret or its Deployments.
    match admin.list_tenant_schemas().await {
        Ok(existing) => {
            if let Some(refusal) = namespace_conflict(&body.name, &existing) {
                warn!(tenant = %body.name, "tenant create refused: {}", refusal.message);
                return refusal.into_response();
            }
        }
        Err(e) => {
            warn!("Failed to create tenant '{}': {}", body.name, e);
            return ApiError::internal_logged("failed to create tenant", &e).into_response();
        }
    }

    let config = TenantConfig {
        // Per CLOACINA-T-0594: schema_name == username == public name.
        // Keeps the public API ergonomic. If we ever need divergence,
        // the canonical name stays the request `name` field.
        schema_name: body.name.clone(),
        username: body.name.clone(),
        password: body.password.clone().unwrap_or_default(),
    };

    match admin.create_tenant(config).await {
        Ok(credentials) => {
            info!(
                tenant = %body.name,
                description = ?body.description,
                "Created tenant"
            );

            // CLOACINA-T-0812: auto-provision initial agent(s) so a fresh tenant
            // comes up with working compute automatically. We only set the
            // desired count here; the CLOACINA-T-0811 control loop + CLOACINA-T-0810 actuator
            // bring the agents up. The write is BEST-EFFORT: if it fails we log
            // a warning and STILL return tenant-created success — auto-provision
            // bookkeeping must not fail tenant creation, and the control loop
            // also reconciles the row on a later tick anyway.
            let initial = initial_desired_count(state.initial_agents, state.default_max_agents);
            if initial > 0 {
                let dal = cloacina::dal::DAL::new(state.database.clone());
                match dal
                    .agent_desired()
                    .set_desired(&credentials.schema_name, initial)
                    .await
                {
                    Err(e) => {
                        warn!(
                            tenant = %credentials.schema_name,
                            initial = initial,
                            error = %e,
                            "auto-provision: failed to set initial desired_count (best-effort; \
                             tenant creation still succeeds — control loop will reconcile later)"
                        );
                    }
                    _ => {
                        info!(
                            tenant = %credentials.schema_name,
                            initial = initial,
                            "auto-provisioned initial agent desired_count"
                        );
                    }
                }
            }

            // CLOACINA-T-1031: start the tenant's runner now, so its reconciler
            // and its schedulers run before any call for the tenant. Best
            // effort: the runner pass makes it on a later tick.
            if let Err(e) =
                crate::tenant_runner_cache::ensure_runner(&state, &credentials.schema_name).await
            {
                warn!(
                    tenant = %credentials.schema_name,
                    error = %e,
                    "tenant runner not started at create; the runner pass retries"
                );
            }

            // Note: password and connection_string intentionally excluded from
            // response to prevent credential leakage (SEC-08). The caller should
            // supply their own password via the request body, or retrieve it
            // through a secure channel.
            audit_record::note(
                Some(&credentials.schema_name),
                AuditEvent::ok(
                    audit_record::actions::TENANT_CREATE,
                    credentials.schema_name.as_str(),
                ),
            );
            (
                StatusCode::CREATED,
                Json(TenantCreatedResponse {
                    name: credentials.schema_name,
                    username: credentials.username,
                    description: body.description,
                }),
            )
                .into_response()
        }
        Err(e) => {
            warn!("Failed to create tenant '{}': {}", body.name, e);
            admin_error_response(
                &body.name,
                "tenant_creation_failed",
                "failed to create tenant",
                &e,
            )
            .into_response()
        }
    }
}

/// Step 4 of the tenant removal (CLOACINA-T-1095). It runs under the fleet
/// lock. It removes the compiler (CLOACINA-T-1034) and the agents of each pool.
/// Then it removes the rows that make the fleet loop start them again. The
/// agents go first, because the actuator reads the pool names from the rows.
/// Each part can run again.
async fn remove_tenant_fleet(state: &AppState, tenant: &str) -> Result<(), String> {
    state
        .fleet_actuator
        .remove_compiler(tenant)
        .await
        .map_err(|e| format!("remove compiler: {e}"))?;
    state
        .fleet_actuator
        .remove_agents(tenant)
        .await
        .map_err(|e| format!("remove agents: {e}"))?;
    DatabaseAdmin::new(state.database.clone())
        .remove_tenant_fleet_rows(tenant)
        .await
        .map_err(|e| format!("delete fleet rows: {e}"))
}

/// How long tenant removal waits for the fleet lock (CLOACINA-T-1095).
pub(crate) const FLEET_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// DELETE /tenants/:schema_name: removes a tenant in a fixed order of steps.
///
/// CLOACINA-T-0581, CLOACINA-T-1095: the steps, in order:
///   1. Revoke each active API key of the tenant, and delete its WebSocket
///      tickets. This closes the auth surface, so new requests fail. Clear the
///      key cache of this server, and send the revocation notice. On the
///      notice, each other server clears its key cache.
///   2. Remove the tenant's `DefaultRunner` from `TenantRunnerCache`, and wait
///      for its graceful shutdown. The shutdown drains the executions in
///      flight, stops the scheduler loop, and closes the DB pool of the tenant.
///   3. Remove the tenant's `Database` from `TenantDatabaseCache`.
///   4. Take the fleet lock, so no fleet tick runs during this step. The
///      actuator removes the tenant's compiler (CLOACINA-T-1034) and its
///      agents. Then the server deletes the tenant's limit, desired count,
///      pools and agent rows. After this, no fleet tick has a reason to start
///      an agent for the tenant.
///   5. `DatabaseAdmin::remove_tenant` runs one transaction. It removes the
///      other rows of the tenant in the admin schema, and writes a
///      `tenant.removed` audit row. It drops the schema and the user. The
///      audit rows of the tenant stay.
///
/// Each step writes a structured audit event with its duration. A step that
/// fails stops the removal. The earlier steps stay committed, so a retry
/// continues from the failed step. Each step is idempotent.
///
/// Closes SEC-14 (stale state after delete) and SEC-17 (caches with no bound
/// that survive a delete).
#[utoipa::path(
    delete,
    path = "/v1/tenants/{schema_name}",
    summary = "Remove a tenant",
    description = "Tears down the tenant step by step. Each step is idempotent: after a failure, call it again to continue.",
    tag = "tenants",
    params(("schema_name" = String, Path, description = "Tenant schema name")),
    responses(
        (status = 200, description = "Tenant removed, with a report of each teardown step", body = TenantRemovedResponse),
        (status = 400, description = "Invalid tenant name. Codes: `tenant_removal_failed`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "A teardown step failed. Call the route again to continue. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn remove_tenant(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(schema_name): Path<String>,
) -> impl IntoResponse {
    let teardown_started = Instant::now();

    // A name that is no tenant name is refused before any step.
    if let Err(e) = cloacina::database::connection::validate_schema_name(&schema_name) {
        return admin_error_response(
            &schema_name,
            "tenant_removal_failed",
            "failed to remove tenant",
            &AdminError::InvalidSchema(e),
        )
        .into_response();
    }

    // Step 1: revoke keys.
    let step_started = Instant::now();
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let revoked_count = match dal.api_keys().revoke_keys_for_tenant(&schema_name).await {
        Ok(n) => n,
        Err(e) => {
            warn!(
                tenant_id = %schema_name,
                error = %e,
                "tenant teardown step 1 (revoke keys) failed"
            );
            audit::log_tenant_teardown_outcome(
                &schema_name,
                false,
                teardown_started.elapsed().as_millis() as u64,
            );
            return ApiError::internal_logged("revoke keys failed", &e).into_response();
        }
    };
    // A WebSocket ticket carries the key it was issued for: it goes with the
    // keys (CLOACINA-T-1095).
    if let Err(e) = dal.ws_tickets().delete_for_tenant(&schema_name).await {
        warn!(
            tenant_id = %schema_name,
            error = %e,
            "tenant teardown step 1 (delete WebSocket tickets) failed"
        );
        audit::log_tenant_teardown_outcome(
            &schema_name,
            false,
            teardown_started.elapsed().as_millis() as u64,
        );
        return ApiError::internal_logged("delete WebSocket tickets failed", &e).into_response();
    }
    // Every server clears its key cache, so the revoked keys fail on each
    // replica now, not after the cache's 30 s.
    if let Err(e) = crate::routes::auth::announce_key_revocation(&state).await {
        warn!(
            tenant_id = %schema_name,
            error = %e,
            "tenant teardown step 1 (key revocation notice) failed"
        );
        audit::log_tenant_teardown_outcome(
            &schema_name,
            false,
            teardown_started.elapsed().as_millis() as u64,
        );
        return ApiError::internal_logged("key revocation notice failed", &e).into_response();
    }
    audit::log_tenant_teardown_step(
        audit::events::TENANT_TEARDOWN_KEYS_REVOKED,
        &schema_name,
        revoked_count,
        step_started.elapsed().as_millis() as u64,
    );

    // Step 2: evict the tenant runner from cache (bounded drain).
    // CLOACINA-T-0581: pathological tasks that ignore cooperative cancellation
    // can't block teardown. Past `tenant_deletion_drain_timeout`, the runner
    // is removed from the cache and we proceed without awaiting its shutdown
    // future. The shutdown continues in the background; any task that
    // ignored cancellation will error on its next DB write once step 4 drops
    // the schema.
    let step_started = Instant::now();
    let evict_outcome = state
        .tenant_runners
        .evict_with_timeout(&schema_name, state.tenant_deletion_drain_timeout)
        .await;
    audit::log_tenant_teardown_step(
        audit::events::TENANT_TEARDOWN_RUNNER_EVICTED,
        &schema_name,
        if evict_outcome.was_present() { 1 } else { 0 },
        step_started.elapsed().as_millis() as u64,
    );
    let runner_evicted = evict_outcome.was_present();

    // Step 3: evict the tenant database from cache.
    let step_started = Instant::now();
    let db_evicted = state.tenant_databases.evict(&schema_name).await;
    audit::log_tenant_teardown_step(
        audit::events::TENANT_TEARDOWN_DB_CACHE_EVICTED,
        &schema_name,
        if db_evicted { 1 } else { 0 },
        step_started.elapsed().as_millis() as u64,
    );

    // Step 4: the tenant's compiler, agents and fleet rows, holding the fleet
    // lock so that no fleet tick starts an agent between the removal and the
    // delete of the rows. A failure stops the teardown here; a retry is safe.
    let step_started = Instant::now();
    let fleet = crate::autoscaler::leader::with_fleet_lock_waiting(
        &state.database,
        FLEET_LOCK_WAIT,
        || remove_tenant_fleet(&state, &schema_name),
    )
    .await;
    match fleet {
        Some(Ok(())) => audit::log_tenant_teardown_step(
            audit::events::TENANT_TEARDOWN_FLEET_REMOVED,
            &schema_name,
            1,
            step_started.elapsed().as_millis() as u64,
        ),
        Some(Err(message)) => {
            warn!(
                tenant_id = %schema_name,
                error = %message,
                "tenant teardown step 4 (compiler, agents, fleet rows) failed"
            );
            audit::log_tenant_teardown_outcome(
                &schema_name,
                false,
                teardown_started.elapsed().as_millis() as u64,
            );
            return ApiError::internal_logged("remove tenant fleet failed", &message)
                .into_response();
        }
        None => {
            warn!(
                tenant_id = %schema_name,
                "tenant teardown step 4: the fleet lock was not free in time"
            );
            audit::log_tenant_teardown_outcome(
                &schema_name,
                false,
                teardown_started.elapsed().as_millis() as u64,
            );
            return ApiError::internal_logged(
                "remove tenant fleet failed",
                "the fleet lock was not free in time",
            )
            .into_response();
        }
    }

    // Step 5: the tenant's rows in the admin schema, schema + user.
    let step_started = Instant::now();
    let admin = DatabaseAdmin::new(state.database.clone());
    match admin.remove_tenant(&schema_name, &schema_name).await {
        Ok(()) => {
            audit::log_tenant_teardown_step(
                audit::events::TENANT_TEARDOWN_SCHEMA_DROPPED,
                &schema_name,
                1,
                step_started.elapsed().as_millis() as u64,
            );
            audit::log_tenant_teardown_outcome(
                &schema_name,
                true,
                teardown_started.elapsed().as_millis() as u64,
            );
            info!(
                tenant_id = %schema_name,
                revoked_keys = revoked_count,
                runner_evicted = runner_evicted,
                db_cache_evicted = db_evicted,
                "tenant teardown complete"
            );
            // A platform row (no tenant): a tenant made later with the same
            // name must not read the delete of the old one as its own
            // (CLOACINA-T-1095). `GET /v1/audit` gives it.
            audit_record::note(
                None,
                AuditEvent::ok(audit_record::actions::TENANT_DELETE, schema_name.as_str())
                    .detail(serde_json::json!({ "revoked_keys": revoked_count })),
            );
            Json(TenantRemovedResponse {
                status: "removed".to_string(),
                schema_name,
                revoked_keys: revoked_count,
                runner_evicted,
                db_cache_evicted: db_evicted,
            })
            .into_response()
        }
        Err(e) => {
            warn!(
                tenant_id = %schema_name,
                error = %e,
                "tenant teardown step 5 (rows, schema, user) failed"
            );
            audit::log_tenant_teardown_outcome(
                &schema_name,
                false,
                teardown_started.elapsed().as_millis() as u64,
            );
            admin_error_response(
                &schema_name,
                "tenant_removal_failed",
                "failed to remove tenant",
                &e,
            )
            .into_response()
        }
    }
}

/// GET /tenants: lists the tenant schemas.
/// Needs the platform admin flag: only platform admins can list the tenants.
#[utoipa::path(
    get,
    path = "/v1/tenants",
    summary = "List tenants",
    description = "Every tenant of the server.",
    tag = "tenants",
    responses(
        (status = 200, description = "Tenant schemas", body = ListResponse<TenantSummary>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_tenants(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    let admin = DatabaseAdmin::new(state.database.clone());

    match admin.list_tenant_schemas().await {
        Ok(schemas) => {
            let items: Vec<TenantSummary> = schemas
                .into_iter()
                .map(|s| TenantSummary { name: s })
                .collect();
            // CLOACINA-T-0594 / API-03: unified `{items, total}` list envelope.
            // CLI's render::list reads body.items consistently across every
            // list endpoint. Per-tenant schema name is rendered under `name`
            // to match the CLOACINA-T-0594 / API-01 unification.
            Json(ListResponse::new(items)).into_response()
        }
        Err(e) => {
            warn!("Failed to list tenants: {}", e);
            ApiError::internal_logged("failed to list tenants", &e).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_error(e: &AdminError) -> ApiError {
        admin_error_response(
            "team_a",
            "tenant_creation_failed",
            "failed to create tenant",
            e,
        )
    }

    /// CLOACINA-T-1035: a tenant that exists gets a 409 that names it.
    #[test]
    fn an_existing_tenant_is_a_conflict_that_names_the_tenant() {
        let e = create_error(&AdminError::TenantExists {
            name: "team_a".to_string(),
        });
        assert_eq!(e.status, StatusCode::CONFLICT);
        assert_eq!(e.code, "tenant_exists");
        assert_eq!(e.message, "tenant 'team_a' already exists");
    }

    /// CLOACINA-T-1035: the text of a SQL failure stays out of the body.
    #[test]
    fn a_sql_failure_is_a_500_with_no_sql_text() {
        let e = create_error(&AdminError::SqlExecution {
            message: "Failed to grant permissions: relation \"pg_authid\" is locked".to_string(),
        });
        assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(e.code, "internal_error");
        assert!(e.message.contains("failed to create tenant"));
        assert!(!e.message.contains("pg_authid"));
        assert!(!e.message.contains("grant"));

        let e = create_error(&AdminError::Pool(
            "connection refused (db:5432)".to_string(),
        ));
        assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!e.message.contains("5432"));
    }

    /// A name that fails validation still gets a 400 that says why.
    #[test]
    fn an_invalid_name_is_a_400_with_the_reason() {
        let schema_err = cloacina::database::connection::validate_schema_name("bad-name")
            .expect_err("a hyphen is not allowed in a schema name");
        let e = create_error(&AdminError::InvalidSchema(schema_err));
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
        assert_eq!(e.code, "tenant_creation_failed");
        assert!(e.message.starts_with("Invalid schema name"));
    }
}
