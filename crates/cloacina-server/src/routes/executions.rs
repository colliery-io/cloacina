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

//! The execution API: start workflows and read the execution status.

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use tracing::{info, warn};

use cloacina::Context;
use cloacina::dal::UnifiedRegistryStorage;
use cloacina::dal::unified::workflow_execution::{ExecutionListFilter, IdPrefix, ListedExecution};
use cloacina::executor::WorkflowExecutor;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina_api_types::{
    CancelExecutionResponse, ExecuteRequest, ExecuteResponse, ExecutionDetail, ExecutionEvent,
    ExecutionEventsResponse, ExecutionSummary, ExecutionTasksResponse, ListExecutionsQuery,
    TaskAttemptOutputDetail, TaskExecutionDetail, TaskOutputQuery, TaskOutputResponse,
    TenantListResponse,
};

use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::json_body::ApiJson;

/// POST /tenants/:tenant_id/workflows/:name/execute: runs a workflow.
///
/// CLOACINA-T-0580: the execution goes through `TenantRunnerCache`. The cache
/// returns (or makes) a `DefaultRunner` bound to the `Database` of the tenant.
/// The execution row and each event go in the tenant's schema, never in the
/// admin schema.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/execute",
    summary = "Run a workflow",
    description = "Starts an execution with the given context. The answer comes when the execution is queued, not when it ends. A priority above the highest the key may set is lowered to that limit.",
    tag = "executions",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Workflow name"),
    ),
    request_body = ExecuteRequest,
    responses(
        (status = 202, description = "Execution scheduled", body = ExecuteResponse),
        (status = 400, description = "A param, the interval, the priority or a secret binding is not valid, or the runner refused the execution. Codes: `execution_failed`, `invalid_interval`, `invalid_priority`, `secret_not_declared`, `workflow_input_invalid`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No workflow of this name is registered in this tenant, or a version of it is in service and this server could not load it. Codes: `workflow_not_found`, `workflow_not_loaded`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The workflow or its schedule is paused. Codes: `workflow_paused`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn execute_workflow(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Extension(grant): Extension<crate::routes::authz::Grant>,
    Path((tenant_id, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<ExecuteRequest>,
) -> impl IntoResponse {
    let (context, provided_ctx) = match run_context_of(body.priority, body.context) {
        Ok(read) => read,
        Err(refused) => return *refused,
    };
    let run_priority = run_priority_for(body.priority, grant.limits);

    // CLOACINA-T-0580: resolve the tenant-scoped Database, then look up
    // (or construct) the per-tenant DefaultRunner from the LRU cache.
    let tenant_db = match tenant_database_for(&state, &tenant_id).await {
        Ok(db) => db,
        Err(refused) => return *refused,
    };
    // CLOACINA-T-0749: refuse to start a new execution for a paused workflow.
    // Pause is a deliberate operator hold; in-flight runs are unaffected, only
    // new ones are blocked. Registry-init / lookup failures fail open (proceed)
    // so a transient registry error never wedges execution.
    if let Some(refused) =
        refuse_before_the_run(&tenant_db, &tenant_id, &name, provided_ctx.as_ref()).await
    {
        return refused;
    }

    // "public" maps to the admin DB/schema, which the GLOBAL runner already
    // operates on (fleet executor registered, reconciler populating the shared
    // Runtime). Reuse it rather than building a redundant per-tenant runner: a
    // separate "public" runner means two scheduler loops polling the same
    // public-schema rows and double-dispatching every task (deduped by the
    // executor claim since CLOACINA-T-0639, but wasteful). Non-public tenants get their
    // own schema-scoped runner from the cache. CLOACINA-T-0639 follow-up.
    let tenant_runner = match tenant_runner_for(&state, &tenant_id, tenant_db).await {
        Ok(runner) => runner,
        Err(refused) => return *refused,
    };

    // CLOACINA-T-1312: this replica may not have loaded a version that is in
    // service yet (its reconcile timer has not come, its runner is new, or a
    // pass is between the unload of the old version and the load of the new
    // one). A miss asks the tenant's reconciler for a pass now, then looks
    // again.
    if !crate::package_load::workflow_loaded(&tenant_runner, &name).await {
        return not_loaded_or_not_found(&state, &tenant_id, &name).await;
    }

    match tenant_runner
        .execute_async_with_priority(&name, context, run_priority)
        .await
    {
        Ok((execution, priority)) => {
            scheduled(
                &state,
                &auth,
                body.priority,
                tenant_id,
                name,
                execution,
                priority,
            )
            .await
        }
        Err(e) => {
            warn!(
                "Failed to execute workflow '{}' for tenant '{}': {}",
                name, tenant_id, e
            );
            ApiError::bad_request("execution_failed", format!("{}", e)).into_response()
        }
    }
}

/// The context of a run, and the context object as the request sent it.
type RunContext = (
    Context<serde_json::Value>,
    Option<serde_json::Map<String, serde_json::Value>>,
);

/// Checks the priority and the context of an execute request, and makes
/// the context of the run. Gives the context and the context object as the
/// request sent it.
fn run_context_of(
    priority: Option<u8>,
    body_context: Option<serde_json::Value>,
) -> Result<RunContext, Box<axum::response::Response>> {
    let mut context = Context::new();

    // CLOACINA-T-1045: a priority outside the scale is a bad request. One
    // inside the scale is never refused: below, it is held to the highest
    // priority this principal may set.
    if let Some(asked) = priority
        && let Err(message) = cloacina_api_types::validate_priority(i64::from(asked))
    {
        return Err(Box::new(
            ApiError::bad_request("invalid_priority", message).into_response(),
        ));
    }

    // CLOACINA-T-0757: capture the provided context object for declared-param
    // validation before it's merged/consumed below.
    let provided_ctx: Option<serde_json::Map<String, serde_json::Value>> =
        body_context.as_ref().and_then(|v| v.as_object()).cloned();

    // CLOACINA-T-1020: a manual run sets the interval of the run in the same
    // keys as a scheduled run. They are checked here: two timestamps, the
    // end after the start.
    if let Some(ctx) = provided_ctx.as_ref()
        && let Err(message) = cloacina::workflow_instance::validate_interval_keys(ctx)
    {
        return Err(Box::new(
            ApiError::bad_request("invalid_interval", message).into_response(),
        ));
    }

    // Merge provided context if any. Route through the SAME merge the
    // instance fire path uses (CLOACINA-T-0859): a `{"$secret": "name"}` value
    // is routed AWAY from the plaintext context into the reserved alias map
    // (names only — the resolved value never enters the durable context), so
    // a direct `workflow run` can bind declared secrets exactly like a
    // scheduled instance does. Reserved scheduler keys are protected too.
    if let Some(ctx_value) = body_context
        && ctx_value.as_object().is_some()
    {
        let params_json = ctx_value.to_string();
        if let Err(e) =
            cloacina::workflow_instance::merge_instance_params(&mut context, &params_json)
        {
            return Err(Box::new(
                ApiError::bad_request(
                    "workflow_input_invalid",
                    format!("invalid execution context: {}", e),
                )
                .into_response(),
            ));
        }
    }
    Ok((context, provided_ctx))
}

/// The checks of an execute request against the registry of the tenant,
/// before a run starts. Gives the answer of a refusal, or `None` to go on.
/// A registry that does not open, and a lookup that fails, let the request
/// go on.
async fn refuse_before_the_run(
    tenant_db: &cloacina::Database,
    tenant_id: &str,
    name: &str,
    provided_ctx: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<axum::response::Response> {
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let registry = WorkflowRegistryImpl::new(storage, tenant_db.clone()).ok()?;
    if let Some(refused) = refuse_not_installed(&registry, tenant_id, name).await {
        return Some(refused);
    }
    if let Some(refused) = refuse_paused(&registry, name).await {
        return Some(refused);
    }
    if let Some(refused) = refuse_undeclared_params(&registry, name, provided_ctx).await {
        return Some(refused);
    }
    // CLOACINA-T-1134: a binding of a secret the package does not
    // declare is refused here, before a run is made.
    refuse_undeclared_bindings(tenant_db, &registry, name, provided_ctx).await
}

/// Refuses a workflow that the registry of the tenant does not hold.
async fn refuse_not_installed(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    tenant_id: &str,
    name: &str,
) -> Option<axum::response::Response> {
    // CLOACINA-T-0901: a non-public tenant may only execute workflows in
    // its OWN registry. `execute_async` resolves the name against the
    // process-shared `Runtime` (populated by every tenant's reconciler),
    // so without this gate a tenant could run a workflow it never
    // installed — a cross-tenant isolation leak. A definitive "not
    // found" fails CLOSED (404); a registry ERROR fails open (proceed)
    // so a transient DB fault never wedges execution. `public` maps to
    // the admin/global catalog and is intentionally exempt (it may serve
    // inventory/global workflows not tracked as tenant packages).
    if tenant_id != "public" {
        match registry.workflow_exists(name).await {
            Ok(false) => {
                return Some(
                    ApiError::new(
                        StatusCode::NOT_FOUND,
                        "workflow_not_found",
                        format!(
                            "workflow '{}' is not registered for tenant '{}'",
                            name, tenant_id
                        ),
                    )
                    .into_response(),
                );
            }
            Ok(true) => {}
            Err(e) => {
                warn!("existence-check failed for workflow '{}': {}", name, e)
            }
        }
    }
    None
}

/// Refuses a paused workflow. A lookup that fails lets the request go on.
async fn refuse_paused(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    name: &str,
) -> Option<axum::response::Response> {
    match registry.is_workflow_paused(name).await {
        Ok(true) => {
            return Some(
                ApiError::new(
                    StatusCode::CONFLICT,
                    "workflow_paused",
                    format!("workflow '{}' is paused; resume it before executing", name),
                )
                .into_response(),
            );
        }
        Ok(false) => {}
        Err(e) => warn!("paused-check failed for workflow '{}': {}", name, e),
    }
    None
}

/// Refuses a context that does not agree with the declared params of the
/// workflow.
async fn refuse_undeclared_params(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    name: &str,
    provided_ctx: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<axum::response::Response> {
    // CLOACINA-T-0757: validate the provided context against the workflow's
    // declared params (COLLIERY-I-0127). Undeclared workflows accept free-form
    // context (empty params → no validation). Registry errors fail open.
    match registry.get_workflow_declared_params(name).await {
        Ok(params) if !params.is_empty() => {
            let errors = validate_declared_params(&params, provided_ctx);
            if !errors.is_empty() {
                return Some(
                    ApiError::bad_request(
                        "workflow_input_invalid",
                        format!("invalid execution context: {}", errors.join("; ")),
                    )
                    .into_response(),
                );
            }
        }
        Ok(_) => {}
        Err(e) => warn!("declared-params lookup failed for '{}': {}", name, e),
    }
    None
}

/// The database of `tenant_id`.
async fn tenant_database_for(
    state: &AppState,
    tenant_id: &str,
) -> Result<cloacina::Database, Box<axum::response::Response>> {
    match state
        .tenant_databases
        .resolve(tenant_id, &state.database)
        .await
    {
        Ok(db) => Ok(db),
        Err(e) => {
            warn!(
                "Failed to resolve tenant database for '{}': {}",
                tenant_id, e
            );
            Err(Box::new(
                ApiError::internal_logged("tenant database unavailable", &e).into_response(),
            ))
        }
    }
}

/// The runner of `tenant_id`. The tenant `public` uses the global runner;
/// another tenant gets its runner from the cache.
async fn tenant_runner_for(
    state: &AppState,
    tenant_id: &str,
    tenant_db: cloacina::Database,
) -> Result<std::sync::Arc<cloacina::DefaultRunner>, Box<axum::response::Response>> {
    if tenant_id == "public" {
        Ok(state.runner.clone())
    } else {
        match state
            .tenant_runners
            .get_or_create(tenant_id, tenant_db)
            .await
        {
            Ok(r) => Ok(r),
            Err(e) => {
                warn!("Failed to acquire tenant runner for '{}': {}", tenant_id, e);
                Err(Box::new(
                    ApiError::internal_logged("tenant runner unavailable", &e).into_response(),
                ))
            }
        }
    }
}

/// Writes the audit record of a run that started. `lowered` tells that
/// the runner lowered the priority that the run asked for.
fn audit_run(
    tenant_id: &str,
    name: &str,
    execution: &cloacina::executor::WorkflowExecution,
    priority: &cloacina_api_types::PriorityGrant,
    notice: Option<&str>,
) {
    let mut detail = serde_json::json!({
        "execution_id": execution.execution_id.to_string(),
        "priority_asked": priority.asked,
        "priority_given": priority.given,
    });
    if let Some(notice) = notice {
        detail["priority_lowered"] = serde_json::Value::Bool(true);
        detail["priority_notice"] = notice.into();
    }
    audit_record::note(
        Some(tenant_id),
        AuditEvent::ok(audit_record::actions::WORKFLOW_RUN, name).detail(detail),
    );
}

/// Marks a run as a manual run of an operator.
async fn mark_manual(
    state: &AppState,
    tenant_id: &str,
    execution: &cloacina::executor::WorkflowExecution,
) {
    // CLOACINA-T-0776: mark this as a manual operator run so the UI can
    // distinguish it from cron/trigger/reactor-driven runs. Best-effort —
    // a tagging failure must not fail the (already-started) execution.
    if let Ok(db) = state
        .tenant_databases
        .resolve(tenant_id, &state.database)
        .await
        && let Err(e) = cloacina::dal::DAL::new(db)
            .workflow_execution()
            .set_trigger_origin(
                cloacina::database::universal_types::UniversalUuid::from(execution.execution_id),
                "manual",
            )
            .await
    {
        warn!(
            "failed to mark execution {} as manual: {}",
            execution.execution_id, e
        );
    }
}

/// The answer to an execute request whose run started. It logs the run,
/// writes the audit record and marks the run as manual. When the runner
/// lowered the priority from `asked`, the log and the answer say so.
async fn scheduled(
    state: &AppState,
    auth: &AuthenticatedKey,
    asked: Option<u8>,
    tenant_id: String,
    name: String,
    execution: cloacina::executor::WorkflowExecution,
    priority: cloacina_api_types::PriorityGrant,
) -> axum::response::Response {
    info!(
        "Executed workflow '{}' for tenant '{}': {}",
        name, tenant_id, execution.execution_id
    );
    // CLOACINA-T-1045: a run that asked for more than its principal
    // may set is lowered, and that is said loudly: here in the log
    // and the audit record, and in the answer.
    // CLOACINA-T-1813: so is a run that the limit of the tenant holds, also
    // one that asks for nothing and gets less than its workflow declares.
    let tenant_notice = if priority.is_held() {
        let limit =
            crate::priority_authority::tenant_limit_to_show(&state.database, &tenant_id).await;
        crate::priority_authority::tenant_notice(&tenant_id, priority, limit)
    } else {
        None
    };
    let priority_notice = tenant_notice.or_else(|| asked.and_then(|_| priority.notice()));
    if let Some(notice) = &priority_notice {
        warn!(
            tenant = %tenant_id,
            workflow = %name,
            key_id = %auth.key_id,
            key_name = %auth.name,
            priority_asked = priority.asked,
            priority_given = priority.given,
            "priority lowered: {notice}"
        );
    }
    audit_run(
        &tenant_id,
        &name,
        &execution,
        &priority,
        priority_notice.as_deref(),
    );
    mark_manual(state, &tenant_id, &execution).await;
    (
        StatusCode::ACCEPTED,
        Json(ExecuteResponse {
            execution_id: execution.execution_id.to_string(),
            workflow_name: name,
            tenant_id,
            status: "scheduled".to_string(),
            priority: Some(priority),
            priority_notice,
        }),
    )
        .into_response()
}

/// The answer to a run request for a workflow that this replica has not
/// loaded, after the requested pass (CLOACINA-T-1312). It is 404
/// `workflow_not_loaded` when a version of the workflow is in service. Then
/// the load refused it, or the pass did not end in time. Else it is 404
/// `workflow_not_found`.
pub(crate) async fn not_loaded_or_not_found(
    state: &AppState,
    tenant_id: &str,
    name: &str,
) -> axum::response::Response {
    // CLOACINA-T-1665: the reason of the last failed load, when one is stored.
    let mut load_error = None;
    let in_service = match state
        .tenant_databases
        .resolve(tenant_id, &state.database)
        .await
    {
        Ok(db) => match WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db) {
            Ok(registry) => {
                load_error = registry.load_error_of_workflow(name).await.unwrap_or(None);
                registry.workflow_exists(name).await.unwrap_or(true)
            }
            Err(_) => true,
        },
        Err(_) => true,
    };
    if in_service {
        warn!(
            tenant = %tenant_id,
            workflow = %name,
            "a version of the workflow is in service but this server has not loaded it"
        );
        ApiError::new(
            StatusCode::NOT_FOUND,
            "workflow_not_loaded",
            match load_error {
                Some(reason) => format!(
                    "workflow '{name}' of tenant '{tenant_id}' is built, but its load failed: \
                     {reason}"
                ),
                None => format!(
                    "workflow '{name}' of tenant '{tenant_id}' is in service but this server \
                     could not load it; the package may have been refused at load (see the \
                     package versions)"
                ),
            },
        )
        .into_response()
    } else {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "workflow_not_found",
            format!(
                "workflow '{}' is not registered for tenant '{}'",
                name, tenant_id
            ),
        )
        .into_response()
    }
}

/// The priority that a run request asks for, with the limit of its principal
/// (CLOACINA-T-1045). A request that names no priority asks for nothing: the
/// declared priority of the workflow applies. A principal whose role has no
/// limit cannot set a priority. The lowest priority is the highest it gets.
pub(crate) fn run_priority_for(
    asked: Option<u8>,
    limits: crate::routes::authz::Limits,
) -> cloacina::execution_planner::RunPriority {
    match asked {
        Some(asked) => cloacina::execution_planner::RunPriority::asked_by(
            asked,
            Some(
                limits
                    .get(crate::routes::authz::LimitKind::MaxPriority)
                    .unwrap_or(cloacina_api_types::LOWEST_PRIORITY),
            ),
        ),
        None => cloacina::execution_planner::RunPriority::default(),
    }
}

/// The priority of a stored execution: asked and given (CLOACINA-T-1045).
/// `None` for a row from before priorities, which has no asked value.
fn priority_of(asked: Option<i32>, given: i32) -> Option<cloacina_api_types::PriorityGrant> {
    asked.map(|asked| cloacina_api_types::PriorityGrant {
        asked: cloacina_api_types::clamp_priority(asked),
        given: cloacina_api_types::clamp_priority(given),
    })
}

/// The default page size of `list_executions` when the client gives no
/// `?limit=`. It is small, so the answer stays small enough for the CLI.
const DEFAULT_EXECUTIONS_LIMIT: i64 = 100;
/// The hard ceiling on `?limit=`. Thus one answer cannot pull the full
/// `workflow_executions` table.
const MAX_EXECUTIONS_LIMIT: i64 = 1000;

/// GET /tenants/:tenant_id/executions: lists the workflow executions.
///
/// **CLOACINA-T-0594 / API-02:** accepts `?status=Failed`, `?workflow_name=foo`
/// and `?limit=N&offset=M`. Before this fix, the route ignored these query
/// params.
///
/// CLOACINA-T-1575: also `?id_prefix=`, `?since=`, `?until=` and
/// `?waiting=true`; `total` counts every execution of the filter; each row
/// has its failed task and its waiting task.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/executions",
    summary = "List executions",
    description = "Newest first. Filter with `status`, `workflow`, `id_prefix` (the first characters of the id), `since` and `until` (the start time) and `waiting`; page with `limit` and `offset`. `total` is the count of every execution of the filter. Each row has the task that failed first, with its error, and the task that has waited longest, with why it waits.",
    tag = "executions",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ListExecutionsQuery,
    ),
    responses(
        (status = 200, description = "Executions page", body = TenantListResponse<ExecutionSummary>),
        (status = 400, description = "Invalid pagination, id prefix or time. Codes: `invalid_pagination`, `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_executions(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
    Query(q): Query<ListExecutionsQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(DEFAULT_EXECUTIONS_LIMIT);
    if !(1..=MAX_EXECUTIONS_LIMIT).contains(&limit) {
        return ApiError::bad_request(
            "invalid_pagination",
            format!("limit must be 1..={}", MAX_EXECUTIONS_LIMIT),
        )
        .into_response();
    }
    let offset = q.offset.unwrap_or(0);
    if offset < 0 {
        return ApiError::bad_request("invalid_pagination", "offset must be >= 0".to_string())
            .into_response();
    }

    let id_prefix = match q.id_prefix.as_deref().map(IdPrefix::parse).transpose() {
        Ok(prefix) => prefix,
        Err(message) => {
            return ApiError::bad_request("invalid_request", format!("id_prefix: {message}"))
                .into_response();
        }
    };
    let (started_since, started_until) = match (
        parse_start_time("since", q.since.as_deref()),
        parse_start_time("until", q.until.as_deref()),
    ) {
        (Ok(since), Ok(until)) => (since, until),
        (Err(e), _) | (_, Err(e)) => return e.into_response(),
    };

    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db);

    let filter = ExecutionListFilter {
        status: q.status,
        workflow_name: q.workflow,
        id_prefix,
        started_since,
        started_until,
        waiting: q.waiting.unwrap_or(false),
        limit,
        offset,
    };

    match dal.workflow_execution().list_filtered(filter).await {
        Ok(page) => {
            // CLOACINA-T-1612: the schedule that started each execution.
            let ids: Vec<_> = page.executions.iter().map(|e| e.execution.id).collect();
            let mut schedules = match cloacina::run_alerts::schedules_of_runs(&dal, &ids).await {
                Ok(schedules) => schedules,
                Err(e) => {
                    return ApiError::internal_logged("read execution triggers failed", &e)
                        .into_response();
                }
            };
            let items: Vec<ExecutionSummary> = page
                .executions
                .into_iter()
                .map(|listed| {
                    let schedule = schedules.remove(&listed.execution.id);
                    execution_summary(listed, schedule)
                })
                .collect();
            // CLOACINA-T-1575: `total` counts every execution of the filter.
            Json(TenantListResponse::with_total(
                tenant_id,
                items,
                usize::try_from(page.total).unwrap_or(0),
            ))
            .into_response()
        }
        Err(e) => {
            warn!(
                "Failed to list executions for tenant '{}': {}",
                tenant_id, e
            );
            ApiError::internal_logged("list executions failed", &e).into_response()
        }
    }
}

/// A start time of the list filter: an RFC 3339 time, or 400
/// `invalid_request` that names the parameter.
fn parse_start_time(
    field: &str,
    value: Option<&str>,
) -> Result<Option<cloacina::database::universal_types::UniversalTimestamp>, ApiError> {
    value
        .map(|v| {
            chrono::DateTime::parse_from_rfc3339(v)
                .map(|t| {
                    cloacina::database::universal_types::UniversalTimestamp(
                        t.with_timezone(&chrono::Utc),
                    )
                })
                .map_err(|_| {
                    ApiError::bad_request(
                        "invalid_request",
                        format!("{field} must be an RFC 3339 time"),
                    )
                })
        })
        .transpose()
}

/// The schedule that started an execution, as the API gives it.
fn execution_trigger(s: cloacina::run_alerts::RunSchedule) -> cloacina_api_types::ExecutionTrigger {
    cloacina_api_types::ExecutionTrigger {
        id: s.schedule_id.0.to_string(),
        schedule_type: s.schedule_type,
        workflow_name: s.workflow_name,
        cron_expression: s.cron_expression,
        trigger_name: s.trigger_name,
    }
}

/// A row of the executions list (CLOACINA-T-1575: with its failed task and
/// its waiting task; CLOACINA-T-1612: with the schedule that started it).
fn execution_summary(
    listed: ListedExecution,
    schedule: Option<cloacina::run_alerts::RunSchedule>,
) -> ExecutionSummary {
    let e = listed.execution;
    ExecutionSummary {
        id: e.id.0.to_string(),
        workflow_name: e.workflow_name,
        status: e.status,
        started_at: e.started_at.0.to_rfc3339(),
        completed_at: e.completed_at.map(|t| t.0.to_rfc3339()),
        trigger_origin: e.trigger_origin,
        trigger: schedule.map(execution_trigger),
        priority: priority_of(e.priority_asked, e.priority),
        failed_task: listed
            .failed_task
            .map(|t| cloacina_api_types::ExecutionFailedTask {
                id: t.task_id.0.to_string(),
                task_name: t.task_name,
                last_error: t.last_error,
            }),
        waiting_task: listed
            .waiting_task
            .map(|t| cloacina_api_types::ExecutionWaitingTask {
                id: t.task_id.0.to_string(),
                task_name: t.task_name,
                wait_reason: cloacina_api_types::TaskWaitReason::new(
                    &t.wait_reason,
                    t.wait_message.unwrap_or_default(),
                ),
                waiting_tasks: t.waiting_tasks as u64,
            }),
    }
}

/// GET /tenants/:tenant_id/executions/:id: the details of an execution.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/executions/{exec_id}",
    summary = "Read an execution",
    description = "One execution, its status, the schedule that started it, and the package versions it runs on with the source of each.",
    tag = "executions",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("exec_id" = String, Path, description = "Execution UUID"),
    ),
    responses(
        (status = 200, description = "Execution detail", body = ExecutionDetail),
        (status = 400, description = "Invalid execution ID. Codes: `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Execution not found. Codes: `execution_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_execution(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, exec_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let id = match uuid::Uuid::parse_str(&exec_id) {
        Ok(id) => id,
        Err(_) => {
            return ApiError::bad_request("invalid_request", "invalid execution ID")
                .into_response();
        }
    };

    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db.clone());
    let universal_id = cloacina::database::universal_types::UniversalUuid(id);

    match dal.workflow_execution().get_by_id(universal_id).await {
        Ok(execution) => {
            // CLOACINA-T-1372: the package versions the run uses, with the
            // source of each.
            let packages = match execution_packages(tenant_db, id).await {
                Ok(packages) => packages,
                Err(e) => {
                    return ApiError::internal_logged("read execution packages failed", &e)
                        .into_response();
                }
            };
            // CLOACINA-T-1568: the schedule that started the execution.
            let trigger = match cloacina::run_alerts::schedule_of_run(&dal, universal_id).await {
                Ok(schedule) => schedule.map(execution_trigger),
                Err(e) => {
                    return ApiError::internal_logged("read execution trigger failed", &e)
                        .into_response();
                }
            };
            // Pass through the stored status string verbatim. Earlier code
            // had a per-variant match that returned the same value, which
            // was redundant. Trust the producer to write a valid status.
            Json(ExecutionDetail {
                tenant_id,
                execution_id: exec_id,
                status: execution.status.as_str().to_string(),
                trigger_origin: execution.trigger_origin,
                trigger,
                priority: priority_of(execution.priority_asked, execution.priority),
                packages,
            })
            .into_response()
        }
        Err(e) => ApiError::not_found("execution_not_found", format!("{}", e)).into_response(),
    }
}

/// The package versions that an execution runs on, from its version pins, with
/// the source of each (CLOACINA-T-1372).
async fn execution_packages(
    tenant_db: cloacina::database::Database,
    execution_id: uuid::Uuid,
) -> Result<Vec<cloacina_api_types::ExecutionPackage>, cloacina::registry::error::RegistryError> {
    let storage = cloacina::dal::UnifiedRegistryStorage::new(tenant_db.clone());
    let registry =
        cloacina::registry::workflow_registry::WorkflowRegistryImpl::new(storage, tenant_db)?;
    Ok(registry
        .pinned_packages_of_execution(execution_id)
        .await?
        .into_iter()
        .map(|p| cloacina_api_types::ExecutionPackage {
            package_name: p.package_name,
            version: p.version,
            package_id: p.package_id.to_string(),
            source: p.source,
        })
        .collect())
}

/// POST /tenants/:tenant_id/executions/:id/cancel: cancels a run
/// (CLOACINA-T-1166).
///
/// The run goes to `Cancelled`. Each of its tasks that has not ended goes to
/// `Cancelled`, and a waiting task never starts. For a task that runs on an
/// agent, the server stops its wait at once and tells the agent to stop the
/// task. A later report of the agent changes nothing. A task that runs in the
/// server's process stops at its next `await` after a heartbeat. Code that does
/// not wait runs to its end, and its result changes nothing.
///
/// A run that has ended does not change: the answer has `cancelled: false`.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/executions/{exec_id}/cancel",
    summary = "Cancel an execution",
    description = "The execution and each task that has not ended go `Cancelled`; a waiting task never starts. An agent running a task is told to stop it. A task running in the server process stops at its next `await` after a heartbeat; code that does not wait runs to its end, and its result changes nothing. An execution that has ended is left as it is: the answer has `cancelled: false`.",
    tag = "executions",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("exec_id" = String, Path, description = "Execution UUID"),
    ),
    responses(
        (status = 200, description = "The run after the cancel", body = CancelExecutionResponse),
        (status = 400, description = "Invalid execution ID. Codes: `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Execution not found in this tenant. Codes: `execution_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn cancel_execution(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, exec_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let id = match uuid::Uuid::parse_str(&exec_id) {
        Ok(id) => id,
        Err(_) => {
            return ApiError::bad_request("invalid_request", "invalid execution ID")
                .into_response();
        }
    };
    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db);
    let outcome = match dal
        .workflow_execution()
        .cancel_run(cloacina::database::universal_types::UniversalUuid(id))
        .await
    {
        Ok(Some(outcome)) => outcome,
        Ok(None) => {
            return ApiError::not_found(
                "execution_not_found",
                format!("execution '{exec_id}' not found"),
            )
            .into_response();
        }
        Err(e) => {
            return ApiError::internal_logged("cancel execution failed", &e).into_response();
        }
    };

    // Decision 2 of CLOACINA-T-1166: the server stops waiting for a cancelled
    // task's agent, and tells the agent. The outbox is the global one.
    let outbox_dal = cloacina::dal::DAL::new(state.database.clone());
    crate::fleet_executor::stop_dispatches(
        &state.fleet_coordinator,
        &outbox_dal,
        &state.delivery_wake,
        &tenant_id,
        &outcome.stopped_dispatches,
        "the run was cancelled",
    )
    .await;

    let status = if outcome.cancelled {
        "Cancelled".to_string()
    } else {
        outcome.previous_status.clone()
    };
    let agents_told = outcome.stopped_dispatches.len() as u64;
    info!(
        tenant_id = %tenant_id,
        execution_id = %exec_id,
        cancelled = outcome.cancelled,
        tasks_cancelled = outcome.tasks_cancelled,
        agents_told,
        "execution cancel"
    );
    let event = AuditEvent::ok(audit_record::actions::EXECUTION_CANCEL, &exec_id).detail(
        serde_json::json!({
            "cancelled": outcome.cancelled,
            "previous_status": outcome.previous_status,
            "tasks_cancelled": outcome.tasks_cancelled,
            "agents_told": agents_told,
        }),
    );
    audit_record::note(Some(&tenant_id), event);

    Json(CancelExecutionResponse {
        tenant_id,
        execution_id: exec_id,
        status,
        cancelled: outcome.cancelled,
        tasks_cancelled: outcome.tasks_cancelled as u64,
        agents_told,
    })
    .into_response()
}

/// GET /tenants/:tenant_id/executions/:id/events: the event log of an
/// execution.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/executions/{exec_id}/events",
    summary = "Read the event log of an execution",
    description = "The events of the execution in order: each has a type, its data, the task it concerns and a sequence number.",
    tag = "executions",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("exec_id" = String, Path, description = "Execution UUID"),
    ),
    responses(
        (status = 200, description = "Execution event log", body = ExecutionEventsResponse),
        (status = 400, description = "Invalid execution ID. Codes: `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_execution_events(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, exec_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let id = match uuid::Uuid::parse_str(&exec_id) {
        Ok(id) => id,
        Err(_) => {
            return ApiError::bad_request("invalid_request", "invalid execution ID")
                .into_response();
        }
    };

    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db);
    let universal_id = cloacina::database::universal_types::UniversalUuid(id);

    match dal.execution_event().list_by_workflow(universal_id).await {
        Ok(events) => {
            // Resolve each event's `task_execution_id` to a task name so the log
            // can say *which* task an event is about (COLLIERY-I-0123 / WS-9).
            // Workflow-scoped events (no task_execution_id) stay unnamed.
            let task_names: std::collections::HashMap<String, String> = dal
                .task_execution()
                .get_all_tasks_for_workflow(universal_id)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|t| (t.id.0.to_string(), t.task_name))
                .collect();

            let items: Vec<ExecutionEvent> = events
                .into_iter()
                .map(|e| ExecutionEvent {
                    id: e.id.0.to_string(),
                    event_type: e.event_type,
                    event_data: e.event_data,
                    task_name: e
                        .task_execution_id
                        .and_then(|tid| task_names.get(&tid.0.to_string()).cloned()),
                    created_at: e.created_at.0.to_rfc3339(),
                    sequence_num: e.sequence_num,
                })
                .collect();
            Json(ExecutionEventsResponse {
                tenant_id,
                execution_id: exec_id,
                events: items,
            })
            .into_response()
        }
        Err(e) => ApiError::internal_logged("get execution events failed", &e).into_response(),
    }
}

/// GET /tenants/:tenant_id/executions/:id/tasks: the task rows of an
/// execution, in the byte order of the task name (CLOACINA-T-1579).
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/executions/{exec_id}/tasks",
    summary = "Read the tasks of an execution",
    description = "One row for each task: its status, attempts, times, errors, and why a waiting task waits. The rows are in the byte order of the task name, on Postgres and SQLite.",
    tag = "executions",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("exec_id" = String, Path, description = "Execution UUID"),
    ),
    responses(
        (status = 200, description = "Per-task execution rows", body = ExecutionTasksResponse),
        (status = 400, description = "Invalid execution ID. Codes: `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_execution_tasks(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, exec_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let id = match uuid::Uuid::parse_str(&exec_id) {
        Ok(id) => id,
        Err(_) => {
            return ApiError::bad_request("invalid_request", "invalid execution ID")
                .into_response();
        }
    };

    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db);
    let universal_id = cloacina::database::universal_types::UniversalUuid(id);

    match dal
        .task_execution()
        .get_all_tasks_for_workflow(universal_id)
        .await
    {
        Ok(tasks) => {
            // CLOACINA-T-1047: the size of the context each task returned.
            // The task rows are served without sizes if this read fails.
            let context_sizes = match dal
                .task_execution_metadata()
                .context_sizes_for_workflow(universal_id)
                .await
            {
                Ok(sizes) => sizes,
                Err(e) => {
                    tracing::warn!(
                        execution_id = %exec_id,
                        error = %e,
                        "could not read task context sizes"
                    );
                    Default::default()
                }
            };
            // CLOACINA-T-1100: the error of each failed attempt. The task
            // rows are served without them if this read fails.
            let mut attempt_errors = match dal
                .task_execution()
                .attempt_errors_for_workflow(universal_id)
                .await
            {
                Ok(errors) => errors,
                Err(e) => {
                    tracing::warn!(
                        execution_id = %exec_id,
                        error = %e,
                        "could not read the errors of failed task attempts"
                    );
                    Default::default()
                }
            };
            // CLOACINA-T-1024: the link to the task's logs, when the server
            // has a log URL template.
            let log_urls = crate::task_logs::url_template();
            let items: Vec<TaskExecutionDetail> = tasks
                .into_iter()
                .map(|t| TaskExecutionDetail {
                    attempt_errors: attempt_errors
                        .remove(&t.id)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|e| cloacina_api_types::TaskAttemptErrorDetail {
                            attempt: e.attempt,
                            message: e.message,
                            details: e.details,
                            failed_at: e.failed_at.0.to_rfc3339(),
                        })
                        .collect(),
                    context_size_bytes: context_sizes.get(&t.id).copied(),
                    id: t.id.0.to_string(),
                    log_url: log_urls.map(|template| {
                        template.render(&tenant_id, &id.to_string(), &t.task_name, t.attempt)
                    }),
                    task_name: t.task_name,
                    status: t.status,
                    started_at: t.started_at.map(|ts| ts.0.to_rfc3339()),
                    completed_at: t.completed_at.map(|ts| ts.0.to_rfc3339()),
                    attempt: t.attempt,
                    max_attempts: t.max_attempts,
                    created_at: t.created_at.0.to_rfc3339(),
                    updated_at: t.updated_at.0.to_rfc3339(),
                    sub_status: t.sub_status,
                    last_error: t.last_error,
                    error_details: t.error_details,
                    // CLOACINA-T-1148: why the task waits, while it does.
                    wait_reason: t.wait_reason.map(|code| {
                        cloacina_api_types::TaskWaitReason::new(
                            &code,
                            t.wait_message.unwrap_or_default(),
                        )
                    }),
                })
                .collect();
            Json(ExecutionTasksResponse {
                tenant_id,
                execution_id: exec_id,
                tasks: items,
            })
            .into_response()
        }
        Err(e) => ApiError::internal_logged("get execution tasks failed", &e).into_response(),
    }
}

/// GET /tenants/:tenant_id/executions/:id/tasks/:task_id/output — the end of
/// the output of each attempt of a task (CLOACINA-T-1091).
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/executions/{exec_id}/tasks/{task_id}/output",
    summary = "Read the output of a task",
    description = "The end of the output of each attempt of the task.",
    tag = "executions",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("exec_id" = String, Path, description = "Execution UUID"),
        ("task_id" = String, Path, description = "Task execution UUID"),
        TaskOutputQuery,
    ),
    responses(
        (status = 200, description = "The stored output of each attempt, in attempt order; empty when none was kept", body = TaskOutputResponse),
        (status = 400, description = "Invalid execution or task ID. Codes: `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_task_output(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, exec_id, task_id)): Path<(String, String, String)>,
    Query(query): Query<TaskOutputQuery>,
) -> impl IntoResponse {
    let (Ok(execution), Ok(task)) = (
        uuid::Uuid::parse_str(&exec_id),
        uuid::Uuid::parse_str(&task_id),
    ) else {
        return ApiError::bad_request("invalid_request", "invalid execution or task ID")
            .into_response();
    };

    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db);
    let execution = cloacina::database::universal_types::UniversalUuid(execution);
    match dal
        .task_execution()
        .attempt_outputs(
            cloacina::database::universal_types::UniversalUuid(task),
            query.attempt,
        )
        .await
    {
        Ok(rows) => Json(TaskOutputResponse {
            tenant_id,
            execution_id: exec_id,
            task_id,
            attempts: rows
                .into_iter()
                // A task of another execution has no output here.
                .filter(|row| row.workflow_execution_id == execution)
                .map(|row| TaskAttemptOutputDetail {
                    attempt: row.attempt,
                    output: row.output,
                    total_bytes: row.total_bytes,
                    cut: row.cut.into(),
                    recorded_at: row.recorded_at.0.to_rfc3339(),
                })
                .collect(),
        })
        .into_response(),
        Err(e) => ApiError::internal_logged("get task output failed", &e).into_response(),
    }
}

/// Validates an execution context against the declared input params of a
/// workflow (CLOACINA-T-0757 / COLLIERY-I-0127). Version 1 checks that required params
/// are present, and that the top-level JSON-Schema `type` matches. Returns
/// error strings that a person can read (empty = valid). Full nested
/// JSON-Schema validation is future work. When the schema of a slot has no
/// simple top-level `type` (enums, oneOf, and so on), the function accepts the
/// value.
pub(crate) fn validate_declared_params(
    params: &[cloacina_api_types::InputSlot],
    provided: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Vec<String> {
    let mut errors = Vec::new();
    for p in params {
        match provided.and_then(|m| m.get(&p.name)) {
            None => {
                if p.encrypted {
                    // CLOACINA-T-1035: a declared secret with no reference.
                    // Say which secret and show the reference to add.
                    errors.push(cloacina::workflow_instance::missing_secret_ref_message(
                        &p.name,
                    ));
                } else if p.required && p.default.is_none() {
                    errors.push(format!("missing required param '{}'", p.name));
                }
            }
            Some(v) => {
                // CLOACINA-T-0859: an encrypted slot (declared via
                // `secrets(...)`) is bound with a `{"$secret": "name"}`
                // reference — never a literal value (which would land the
                // plaintext in the durable context).
                if p.encrypted {
                    let is_secret_ref = v
                        .as_object()
                        .map(|o| o.len() == 1 && o.get("$secret").is_some_and(|s| s.is_string()))
                        .unwrap_or(false);
                    if !is_secret_ref {
                        errors.push(format!(
                            "secret '{}' must be bound via {{\"$secret\": \"name\"}}, \
                             not a literal value",
                            p.name
                        ));
                    }
                    continue;
                }
                if let Some(expected) = p.schema.get("type").and_then(|t| t.as_str())
                    && !json_value_matches_type(v, expected)
                {
                    errors.push(format!(
                        "param '{}' expects type '{}', got {}",
                        p.name,
                        expected,
                        json_type_name(v)
                    ));
                }
            }
        }
    }
    errors
}

/// The secret bindings (`binding name -> stored secret`) of the params of a
/// request: each top-level `{"$secret": "<stored>"}` value. Names only.
pub(crate) fn request_secret_bindings(
    params: Option<&serde_json::Map<String, serde_json::Value>>,
) -> std::collections::BTreeMap<String, String> {
    params
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| {
            cloacina::workflow_instance::secret_ref_target(v)
                .ok()
                .flatten()
                .map(|stored| (k.clone(), stored))
        })
        .collect()
}

/// CLOACINA-T-1134: refuses, with 400 `secret_not_declared`, a request that
/// binds a secret name that the package of the workflow does not declare. The
/// declaration is the one that dispatch reads: the stored metadata document of
/// the active version of the package. Without this check, the run starts, and
/// dispatch refuses the secret to each of its tasks.
///
/// A registry or database error lets the request through, with a warning, as
/// the other checks of these routes do.
pub(crate) async fn refuse_undeclared_bindings(
    tenant_db: &cloacina::Database,
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    name: &str,
    params: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<axum::response::Response> {
    let bindings = request_secret_bindings(params);
    if bindings.is_empty() {
        return None;
    }
    let package = match registry.package_of_workflow(name).await {
        Ok(Some(package)) => package,
        // Not in this tenant's registry: no package declares anything.
        Ok(None) => name.to_string(),
        Err(e) => {
            warn!("package lookup failed for workflow '{}': {}", name, e);
            return None;
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db.clone());
    match cloacina::security::undeclared_run_binding(&dal, &package, &bindings).await {
        Ok(Some(refused)) => {
            Some(ApiError::bad_request("secret_not_declared", refused.message).into_response())
        }
        Ok(None) => None,
        Err(e) => {
            warn!(
                "declared-secrets lookup failed for package '{}': {}",
                package, e
            );
            None
        }
    }
}

/// Validates one JSON value against the schema of one slot (COLLIERY-I-0127
/// CLOACINA-T-0759). Surfaces that accept one value, not a named map, use it
/// (accumulator inject). Returns an error message, or `None` when the value is
/// valid or the slot has no type.
pub(crate) fn validate_value_against_schema(
    value: &serde_json::Value,
    schema: &serde_json::Value,
) -> Option<String> {
    if let Some(expected) = schema.get("type").and_then(|t| t.as_str())
        && !json_value_matches_type(value, expected)
    {
        return Some(format!(
            "expects type '{}', got {}",
            expected,
            json_type_name(value)
        ));
    }
    None
}

pub(crate) fn json_value_matches_type(v: &serde_json::Value, expected: &str) -> bool {
    match expected {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "null" => v.is_null(),
        // Unknown/compound schema type — don't reject (v1 limitation).
        _ => true,
    }
}

pub(crate) fn json_type_name(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod input_validation_tests {
    use super::*;
    use cloacina::input_interface::schema_for;
    use cloacina_api_types::InputSlot;

    fn obj(pairs: &[(&str, serde_json::Value)]) -> serde_json::Map<String, serde_json::Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    // ----- CLOACINA-T-1045: the priority of a run request -----

    use crate::routes::authz::Role;
    use cloacina_api_types::PriorityGrant;

    /// What a principal of `role` gets when its run asks for `asked`.
    fn granted(role: Role, asked: u8) -> PriorityGrant {
        let run = run_priority_for(Some(asked), role.default_limits());
        match run.limit {
            Some(limit) => PriorityGrant::held_to(run.asked.unwrap(), Some(limit)),
            None => PriorityGrant::unlimited(run.asked.unwrap()),
        }
    }

    #[test]
    fn a_write_key_that_asks_for_more_than_5_gets_5_and_a_notice() {
        let grant = granted(Role::Write, 2);
        assert_eq!((grant.asked, grant.given), (2, 5));
        let notice = grant.notice().expect("a notice");
        assert!(notice.contains("priority 2 was asked"), "{notice}");
        assert!(notice.contains("priority 5 was given"), "{notice}");
        // Inside its limit it gets what it asks for, with no notice.
        let grant = granted(Role::Write, 8);
        assert_eq!((grant.asked, grant.given), (8, 8));
        assert!(grant.notice().is_none());
    }

    #[test]
    fn an_admin_key_gets_the_priority_it_asks_for() {
        let grant = granted(Role::Admin, 0);
        assert_eq!((grant.asked, grant.given), (0, 0));
        assert!(grant.notice().is_none());
    }

    #[test]
    fn a_role_with_no_priority_limit_gets_the_lowest_priority() {
        for role in [Role::Read, Role::Agent] {
            let grant = granted(role, 5);
            assert_eq!(grant.given, 10, "{role:?}");
            assert!(grant.notice().is_some());
        }
    }

    #[test]
    fn a_request_with_no_priority_asks_for_nothing() {
        let run = run_priority_for(None, Role::Write.default_limits());
        assert_eq!(run, cloacina::execution_planner::RunPriority::default());
    }

    #[test]
    fn a_stored_execution_shows_asked_and_given() {
        assert_eq!(
            priority_of(Some(2), 5),
            Some(PriorityGrant { asked: 2, given: 5 })
        );
        // A row from before priorities has no asked value.
        assert_eq!(priority_of(None, 5), None);
    }

    #[test]
    fn missing_required_param_errors() {
        let params = vec![InputSlot::required("order_id", schema_for::<String>())];
        let errors = validate_declared_params(&params, Some(&obj(&[])));
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("order_id"));
    }

    /// CLOACINA-T-1035: a declared secret with no reference in the context.
    /// The error names the secret and shows the form of the reference.
    #[test]
    fn unbound_declared_secret_names_the_secret_and_shows_the_reference() {
        let params = vec![InputSlot::secret("report_key")];
        for provided in [None, Some(obj(&[]))] {
            let errors = validate_declared_params(&params, provided.as_ref());
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert!(errors[0].contains("secret 'report_key'"), "{errors:?}");
            assert!(
                errors[0].contains(r#"{"report_key": {"$secret": "<name of a stored secret>"}}"#),
                "{errors:?}"
            );
            assert!(!errors[0].contains("missing required param"), "{errors:?}");
        }
    }

    #[test]
    fn optional_with_default_omitted_is_ok() {
        let params = vec![InputSlot::optional(
            "limit",
            schema_for::<u32>(),
            Some(serde_json::json!(100)),
        )];
        assert!(validate_declared_params(&params, Some(&obj(&[]))).is_empty());
    }

    #[test]
    fn wrong_type_errors() {
        let params = vec![InputSlot::required("order_id", schema_for::<String>())];
        let provided = obj(&[("order_id", serde_json::json!(42))]);
        let errors = validate_declared_params(&params, Some(&provided));
        assert_eq!(errors.len(), 1, "{:?}", errors);
        assert!(errors[0].contains("string"));
    }

    #[test]
    fn correct_input_passes() {
        let params = vec![
            InputSlot::required("order_id", schema_for::<String>()),
            InputSlot::optional("limit", schema_for::<u32>(), Some(serde_json::json!(100))),
        ];
        let provided = obj(&[
            ("order_id", serde_json::json!("A-1")),
            ("limit", serde_json::json!(5)),
        ]);
        assert!(validate_declared_params(&params, Some(&provided)).is_empty());
    }

    #[test]
    fn undeclared_workflow_skips_validation() {
        assert!(validate_declared_params(&[], Some(&obj(&[]))).is_empty());
    }

    #[test]
    fn value_against_schema_typed_ok_and_mismatch() {
        // CLOACINA-T-0759: single-value validator (accumulator inject path).
        let string_schema = schema_for::<String>();
        assert!(validate_value_against_schema(&serde_json::json!("hi"), &string_schema).is_none());
        let err = validate_value_against_schema(&serde_json::json!(42), &string_schema);
        assert!(err.is_some());
        assert!(err.unwrap().contains("string"));
    }

    #[test]
    fn value_against_permissive_schema_accepts_anything() {
        // Untyped boundary → permissive {} schema → accept any event.
        let any = serde_json::json!({});
        assert!(validate_value_against_schema(&serde_json::json!(42), &any).is_none());
        assert!(validate_value_against_schema(&serde_json::json!("x"), &any).is_none());
    }
}
