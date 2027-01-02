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

//! The API of named workflow instances (CLOACINA-T-0894).
//!
//! COLLIERY-I-0115 added named, scheduled workflow instances with bound params. Before
//! this module, only the embedded runner registered them
//! (`DefaultRunner::register_cron_workflow_instance`). The server could bind
//! params for one execution with `workflow run --context`. It could not make a
//! persistent named instance.
//!
//! An instance is a `schedules` row with `instance_name` and the resolved
//! `params` JSON. At fire time, the merge gives those params as top-level
//! context keys. Thus the execution path needs no change.
//!
//! The tenant rule is the same as on each other route here. All reads and
//! writes go through the tenant's `Database` from `TenantDatabaseCache`. Thus
//! an instance of tenant A is not in the schema of tenant B. A request across
//! tenants gets 404, and no other error code tells that the instance exists.

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::IntoResponse,
};
use tracing::warn;

use cloacina_api_types::{
    CreateInstanceRequest, DeleteInstanceResponse, ListInstancesQuery, TenantListResponse,
    WorkflowInstanceSummary,
};

use cloacina::CronEvaluator;
use cloacina::dal::UnifiedRegistryStorage;
use cloacina::database::universal_types::UniversalTimestamp;
use cloacina::models::schedule::{CronScheduleOptions, NewSchedule, Schedule};
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;

use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::executions::{refuse_undeclared_bindings, validate_declared_params};
use crate::routes::json_body::ApiJson;

const DEFAULT_INSTANCES_LIMIT: i64 = 100;
const MAX_INSTANCES_LIMIT: i64 = 1000;

/// Wakes the cron scheduler of the tenant after a change to a schedule row
/// (CLOACINA-T-0927).
///
/// These routes write the `schedules` row through the DAL directly. They do
/// not use the embedded `register_cron_*` API, which sends its own
/// notification. Without this wake, the scheduler sleeps on to an old cached
/// due time, and a new instance never fires. Its 30 s backstop does not help.
///
/// The trigger tick of 1 s sets the cron sleep again on each loop, before the
/// sleep can end. The CLOACINA-T-0927 live-stack lane found this. The starvation itself
/// is a separate defect that existed before.
///
/// This is best effort: the function logs a missing runner and continues. The
/// row is already committed. The schedule fires when another event sets the
/// timer again.
pub(crate) async fn wake_cron_scheduler(
    state: &AppState,
    tenant_id: &str,
    tenant_db: cloacina::Database,
) {
    let runner = if tenant_id == "public" {
        Some(state.runner.clone())
    } else {
        match state
            .tenant_runners
            .get_or_create(tenant_id, tenant_db)
            .await
        {
            Ok(r) => Some(r),
            Err(e) => {
                warn!(
                    "could not reach tenant runner for '{}' to re-arm cron: {}",
                    tenant_id, e
                );
                None
            }
        }
    };
    if let Some(r) = runner {
        r.notify_cron_change();
    }
}

/// Maps a stored `schedules` row onto the wire type.
///
/// The row stores `params` as a JSON *string*. When the params of a row do not
/// parse, the summary has `None`, and the full list does not fail. Thus an
/// operator still sees the binding and can delete it.
fn to_summary(s: Schedule) -> WorkflowInstanceSummary {
    WorkflowInstanceSummary {
        id: s.id.0.to_string(),
        workflow_name: s.workflow_name,
        instance_name: s.instance_name.unwrap_or_default(),
        params: s
            .params
            .as_deref()
            .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok()),
        cron_expression: s.cron_expression,
        timezone: s.timezone,
        catchup_policy: s.catchup_policy,
        max_active_runs: s
            .max_active_runs
            .and_then(|limit| u32::try_from(limit).ok()),
        enabled: s.enabled.is_true(),
        paused: s.paused.is_true(),
        next_run_at: s.next_run_at.map(|t| t.0.to_rfc3339()),
        last_run_at: s.last_run_at.map(|t| t.0.to_rfc3339()),
        created_at: s.created_at.0.to_rfc3339(),
        priority: None,
        priority_notice: None,
    }
}

/// [`to_summary`] with the priority of the schedule (CLOACINA-T-1123).
async fn to_summary_with_priority(
    state: &AppState,
    tenant_id: &str,
    dal: &cloacina::dal::DAL,
    s: Schedule,
) -> WorkflowInstanceSummary {
    let id = s.id.0;
    let mut summary = to_summary(s);
    let (priority, notice) =
        crate::priority_authority::schedule_priority(state, tenant_id, dal, id).await;
    summary.priority = priority;
    summary.priority_notice = notice;
    summary
}

/// POST /tenants/:tenant_id/workflows/:name/instances: makes a named instance.
///
/// The route checks the params against the declared `params(...)` slots of
/// the workflow. It uses `validate_declared_params`, as the execute route
/// does. Thus nobody can make a scheduled instance with a binding that fails
/// at each fire. The failure shows at once, not at a later fire.
///
/// `cron` is optional. Without it, the instance has **no schedule**. It is a
/// durable named param binding with `next_run_at = NULL`. The due query of the
/// scheduler never selects it (`NULL <= now` is never true).
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/instances",
    summary = "Create a named instance",
    description = "A named binding of the workflow with its own params and priority, and an optional cron schedule.",
    tag = "instances",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Workflow name"),
    ),
    request_body = CreateInstanceRequest,
    responses(
        (status = 200, description = "Instance created", body = WorkflowInstanceSummary),
        (status = 400, description = "The instance name, the params, the priority, the cron expression, the timezone or a schedule option is not valid. Codes: `instance_params_invalid`, `invalid_cron`, `invalid_instance_name`, `invalid_priority`, `invalid_schedule_options`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "Instance name already exists for this workflow. Codes: `instance_exists`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
// Cognitive complexity 53 (limit 25), 25 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn create_instance(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<CreateInstanceRequest>,
) -> impl IntoResponse {
    if body.instance_name.trim().is_empty() {
        return ApiError::bad_request(
            "invalid_instance_name",
            "instance_name must not be empty".to_string(),
        )
        .into_response();
    }
    // CLOACINA-T-1123: a priority outside the scale is a bad request. One
    // inside it is never refused: each fire is held to the creator's limit.
    if let Some(asked) = body.priority
        && let Err(message) = cloacina_api_types::validate_priority(i64::from(asked))
    {
        return ApiError::bad_request("invalid_priority", message).into_response();
    }

    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            warn!(
                "Failed to resolve tenant database for '{}': {}",
                tenant_id, e
            );
            return ApiError::internal_logged("tenant database unavailable", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db.clone());

    // Reject a duplicate up front. The read-then-write is not atomic, so a
    // concurrent create of the same name can still slip past here; that is
    // caught below when the insert violates the unique index.
    match dal
        .schedule()
        .find_by_instance_name(&name, &body.instance_name)
        .await
    {
        Ok(Some(_)) => {
            return ApiError::conflict(
                "instance_exists",
                format!(
                    "instance '{}' already exists for workflow '{}'",
                    body.instance_name, name
                ),
            )
            .into_response();
        }
        Ok(None) => {}
        Err(e) => return ApiError::internal_logged("create instance failed", &e).into_response(),
    }

    // Validate the bound params against the workflow's declared slots — the
    // same check the execute route performs on a per-run context. A registry
    // lookup failure fails OPEN (matching execute_workflow) so an instance can
    // still be created for a workflow whose metadata is unavailable.
    let provided = body.params.as_ref().and_then(|v| v.as_object());
    {
        let storage = UnifiedRegistryStorage::new(tenant_db.clone());
        if let Ok(registry) = WorkflowRegistryImpl::new(storage, tenant_db.clone()) {
            match registry.get_workflow_declared_params(&name).await {
                Ok(slots) if !slots.is_empty() => {
                    let errors = validate_declared_params(&slots, provided);
                    if !errors.is_empty() {
                        return ApiError::bad_request(
                            "instance_params_invalid",
                            format!("invalid instance params: {}", errors.join("; ")),
                        )
                        .into_response();
                    }
                }
                Ok(_) => {}
                Err(e) => warn!("declared-params lookup failed for '{}': {}", name, e),
            }

            // CLOACINA-T-1134: a binding of a secret the package does not
            // declare is refused here, before the schedule row is made. The
            // check reads the version active now; each fire pins the version
            // active at that time.
            if let Some(refused) =
                refuse_undeclared_bindings(&tenant_db, &registry, &name, provided).await
            {
                return refused;
            }
        }
    }

    let timezone = body.timezone.clone().unwrap_or_else(|| "UTC".to_string());

    // The options of the schedule (CLOACINA-T-1020). They describe a cron
    // schedule, so an instance with no `cron` cannot carry them.
    let schedule_options = match CronScheduleOptions::from_declared(
        body.catchup_policy.as_deref(),
        body.max_active_runs,
    ) {
        Ok(options) => options,
        Err(e) => {
            return ApiError::bad_request("invalid_schedule_options", e).into_response();
        }
    };
    if body.cron.is_none() && schedule_options != CronScheduleOptions::default() {
        return ApiError::bad_request(
            "invalid_schedule_options",
            "catchup_policy and max_active_runs need a cron expression".to_string(),
        )
        .into_response();
    }

    // Build the row. A cron expression is validated and its first fire computed
    // now, so a bad expression is a 400 rather than a schedule that silently
    // never runs.
    let mut new_schedule = match body.cron.as_deref() {
        Some(cron) => {
            if let Err(e) = CronEvaluator::validate(cron, &timezone) {
                return ApiError::bad_request(
                    "invalid_cron",
                    format!("invalid cron expression or timezone: {}", e),
                )
                .into_response();
            }
            let evaluator = match CronEvaluator::new(cron, &timezone) {
                Ok(ev) => ev,
                Err(e) => {
                    return ApiError::bad_request(
                        "invalid_cron",
                        format!("invalid cron expression or timezone: {}", e),
                    )
                    .into_response();
                }
            };
            let next_run = match evaluator.next_execution(chrono::Utc::now()) {
                Ok(t) => t,
                Err(e) => {
                    return ApiError::bad_request(
                        "invalid_cron",
                        format!("could not compute next execution: {}", e),
                    )
                    .into_response();
                }
            };
            let mut s = NewSchedule::cron(&name, cron, UniversalTimestamp(next_run));
            s.timezone = Some(timezone.clone());
            s
        }
        None => {
            // Unscheduled: a durable named binding. `next_run_at` stays NULL so
            // the due-query can never select it.
            let mut s = NewSchedule::cron(&name, "", UniversalTimestamp(chrono::Utc::now()));
            s.cron_expression = None;
            s.next_run_at = None;
            s.timezone = Some(timezone.clone());
            s
        }
    };

    schedule_options.apply_to(&mut new_schedule);
    new_schedule.instance_name = Some(body.instance_name.clone());
    new_schedule.params = match &body.params {
        Some(v) => match serde_json::to_string(v) {
            Ok(s) => Some(s),
            Err(e) => {
                return ApiError::bad_request(
                    "instance_params_invalid",
                    format!("params are not serializable: {}", e),
                )
                .into_response();
            }
        },
        None => None,
    };
    if let Some(enabled) = body.enabled {
        new_schedule.enabled = Some(cloacina::database::universal_types::UniversalBool::new(
            enabled,
        ));
    }

    match dal.schedule().create(new_schedule).await {
        Ok(schedule) => {
            tracing::info!(
                "Created workflow instance '{}' of '{}' for tenant '{}'",
                body.instance_name,
                name,
                tenant_id
            );
            // CLOACINA-T-1123: the instance keeps its priority and its
            // creator, before the scheduler is woken for its first fire.
            if let Some(asked) = body.priority {
                crate::priority_authority::record_schedule_priority(
                    &state,
                    &tenant_id,
                    &dal,
                    schedule.id.0,
                    asked,
                    &auth,
                )
                .await;
            }
            // Re-arm the scheduler, or a scheduled instance sits there never
            // firing (CLOACINA-T-0927).
            wake_cron_scheduler(&state, &tenant_id, tenant_db).await;
            let summary = to_summary_with_priority(&state, &tenant_id, &dal, schedule).await;
            let mut detail =
                serde_json::json!({ "workflow": name, "schedule_id": summary.id.clone() });
            if let Some(grant) = summary.priority {
                detail["priority_asked"] = grant.asked.into();
                detail["priority_given"] = grant.given.into();
                if grant.is_held() {
                    detail["priority_lowered"] = true.into();
                    detail["priority_notice"] = summary.priority_notice.clone().into();
                }
            }
            let event = AuditEvent::ok(audit_record::actions::INSTANCE_CREATE, &body.instance_name);
            audit_record::note(Some(&tenant_id), event.detail(detail));
            Json(summary).into_response()
        }
        Err(e) => {
            // The unique index on (workflow_name, instance_name) is the real
            // arbiter when two creates race the pre-check above.
            let msg = format!("{}", e);
            if msg.contains("duplicate") || msg.contains("UNIQUE") || msg.contains("unique") {
                return ApiError::conflict(
                    "instance_exists",
                    format!(
                        "instance '{}' already exists for workflow '{}'",
                        body.instance_name, name
                    ),
                )
                .into_response();
            }
            warn!(
                "Failed to create instance '{}' of '{}' for tenant '{}': {}",
                body.instance_name, name, tenant_id, e
            );
            ApiError::internal_logged("create instance failed", &msg).into_response()
        }
    }
}

/// GET /tenants/:tenant_id/workflows/:name/instances: lists the named
/// instances of a workflow.
///
/// The list excludes anonymous schedules (cron rows with no `instance_name`).
/// This endpoint is for named bindings. The trigger endpoints list all
/// schedules.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/instances",
    summary = "List the instances of a workflow",
    description = "The named instances of the workflow. Page with `limit` and `offset`.",
    tag = "instances",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Workflow name"),
        ListInstancesQuery,
    ),
    responses(
        (status = 200, description = "Instances for this workflow", body = TenantListResponse<WorkflowInstanceSummary>),
        (status = 400, description = "Invalid pagination. Codes: `invalid_pagination`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_instances(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
    Query(q): Query<ListInstancesQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(DEFAULT_INSTANCES_LIMIT);
    if !(1..=MAX_INSTANCES_LIMIT).contains(&limit) {
        return ApiError::bad_request(
            "invalid_pagination",
            format!("limit must be 1..={}", MAX_INSTANCES_LIMIT),
        )
        .into_response();
    }
    let offset = q.offset.unwrap_or(0);
    if offset < 0 {
        return ApiError::bad_request("invalid_pagination", "offset must be >= 0".to_string())
            .into_response();
    }

    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database unavailable", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db);

    match dal.schedule().find_by_workflow(&name).await {
        Ok(schedules) => {
            let page: Vec<Schedule> = schedules
                .into_iter()
                .filter(|s| s.instance_name.is_some())
                .skip(offset as usize)
                .take(limit as usize)
                .collect();
            let mut items: Vec<WorkflowInstanceSummary> = Vec::with_capacity(page.len());
            for s in page {
                items.push(to_summary_with_priority(&state, &tenant_id, &dal, s).await);
            }
            Json(TenantListResponse::new(tenant_id, items)).into_response()
        }
        Err(e) => {
            warn!(
                "Failed to list instances of '{}' for tenant '{}': {}",
                name, tenant_id, e
            );
            ApiError::internal_logged("list instances failed", &e).into_response()
        }
    }
}

/// GET /tenants/:tenant_id/workflows/:name/instances/:instance: one instance.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
    summary = "Read an instance",
    description = "One named instance of the workflow.",
    tag = "instances",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Workflow name"),
        ("instance" = String, Path, description = "Instance name"),
    ),
    responses(
        (status = 200, description = "Instance detail", body = WorkflowInstanceSummary),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Instance not found. Codes: `instance_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_instance(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name, instance)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database unavailable", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db);

    match dal.schedule().find_by_instance_name(&name, &instance).await {
        Ok(Some(s)) => {
            Json(to_summary_with_priority(&state, &tenant_id, &dal, s).await).into_response()
        }
        Ok(None) => ApiError::not_found(
            "instance_not_found",
            format!("instance '{}' of workflow '{}' not found", instance, name),
        )
        .into_response(),
        Err(e) => ApiError::internal_logged("get instance failed", &e).into_response(),
    }
}

/// DELETE /tenants/:tenant_id/workflows/:name/instances/:instance: removes a
/// named instance.
///
/// Deletes the binding and its schedule. Executions in flight that this
/// instance started continue. Only the future fires stop.
#[utoipa::path(
    delete,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
    summary = "Delete an instance",
    description = "Removes the instance and its schedule. Executions it started stay.",
    tag = "instances",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Workflow name"),
        ("instance" = String, Path, description = "Instance name"),
    ),
    responses(
        (status = 200, description = "Instance deleted", body = DeleteInstanceResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Instance not found. Codes: `instance_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
// Cognitive complexity 30 (limit 25), 9 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn delete_instance(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name, instance)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database unavailable", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db.clone());

    let schedule = match dal.schedule().find_by_instance_name(&name, &instance).await {
        Ok(Some(s)) => s,
        Ok(None) => {
            return ApiError::not_found(
                "instance_not_found",
                format!("instance '{}' of workflow '{}' not found", instance, name),
            )
            .into_response();
        }
        Err(e) => return ApiError::internal_logged("delete instance failed", &e).into_response(),
    };

    match dal.schedule().delete(schedule.id).await {
        Ok(()) => {
            tracing::info!(
                "Deleted workflow instance '{}' of '{}' for tenant '{}'",
                instance,
                name,
                tenant_id
            );
            // CLOACINA-T-1123: its priority record goes with it.
            if let Err(e) = dal
                .priority_grants()
                .delete(
                    cloacina::dal::unified::priority_grants::KIND_SCHEDULE,
                    &schedule.id.0.to_string(),
                )
                .await
            {
                warn!(tenant = %tenant_id, error = %e, "the priority record of the deleted instance was not removed");
            }
            // Re-arm against the REMAINING schedules (CLOACINA-T-0927).
            wake_cron_scheduler(&state, &tenant_id, tenant_db).await;
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(audit_record::actions::INSTANCE_DELETE, instance.as_str())
                    .detail(serde_json::json!({ "workflow": name })),
            );
            Json(DeleteInstanceResponse {
                tenant_id,
                workflow_name: name,
                instance_name: instance,
                deleted: true,
            })
            .into_response()
        }
        Err(e) => {
            warn!(
                "Failed to delete instance '{}' of '{}' for tenant '{}': {}",
                instance, name, tenant_id, e
            );
            ApiError::internal_logged("delete instance failed", &e).into_response()
        }
    }
}
