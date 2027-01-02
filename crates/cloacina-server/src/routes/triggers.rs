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

//! The trigger schedule API: a read-only list of cron and trigger schedules.

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use tracing::warn;

use axum::extract::Query;

use cloacina_api_types::{
    DeclaredSurface, FireTriggerRequest, FireTriggerResponse, FiredExecution, InputSlot,
    ListTriggersQuery, NotStartedWorkflow, TenantListResponse, TriggerDetailResponse,
    TriggerExecution, TriggerPauseResponse, TriggerScheduleInfo, TriggerScheduleSummary,
};

use cloacina::dal::UnifiedRegistryStorage;
use cloacina::database::universal_types::UniversalUuid;
use cloacina::executor::{WorkflowExecutionError, WorkflowExecutor};
use cloacina::models::schedule::Schedule;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;

use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::executions::validate_declared_params;
use crate::routes::instances::wake_cron_scheduler;
use crate::routes::json_body::ApiJson;

const DEFAULT_TRIGGERS_LIMIT: i64 = 100;
const MAX_TRIGGERS_LIMIT: i64 = 1000;

/// The code of a workflow that this server could not load.
const NOT_LOADED: &str = "workflow_not_loaded";
/// The code of a workflow whose execution the runner refused.
const START_FAILED: &str = "execution_failed";

/// The schedule that the path segment `key` of a trigger route names
/// (CLOACINA-T-1570). A schedule id names one cron or trigger schedule. Any
/// other key is a trigger name or a workflow name, and names the newest
/// schedule that has it. Two cron schedules of one workflow share the
/// workflow name, so only the id tells them apart.
async fn find_schedule(
    dal: &cloacina::dal::DAL,
    key: &str,
) -> Result<Option<Schedule>, cloacina::error::ValidationError> {
    if let Ok(id) = uuid::Uuid::parse_str(key)
        && let Ok(schedule) = dal.schedule().get_by_id(UniversalUuid(id)).await
        && schedule.schedule_type != "backfill"
    {
        return Ok(Some(schedule));
    }
    let schedules = dal
        .schedule()
        .list(None, false, MAX_TRIGGERS_LIMIT, 0)
        .await?;
    Ok(schedules
        .into_iter()
        .find(|s| s.trigger_name.as_deref() == Some(key) || s.workflow_name == key))
}

/// GET /tenants/:tenant_id/triggers: lists all schedules (cron and trigger).
///
/// CLOACINA-T-0579: the route uses the tenant's `Database` from
/// `TenantDatabaseCache`. Thus the `SELECT FROM schedules` reads the tenant's
/// schema, not the admin schema. Closes SEC-02.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/triggers",
    summary = "List schedules",
    description = "Every cron and trigger schedule of the tenant.",
    tag = "triggers",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ListTriggersQuery,
    ),
    responses(
        (status = 200, description = "Schedules page (cron + trigger)", body = TenantListResponse<TriggerScheduleSummary>),
        (status = 400, description = "Invalid pagination. Codes: `invalid_pagination`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_triggers(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
    Query(q): Query<ListTriggersQuery>,
) -> impl IntoResponse {
    // CLOACINA-T-0596 / API-10: client-bounded pagination. Defaults match
    // the historical hardcoded `LIMIT 100`; explicit caps prevent a
    // pathological `?limit=1000000` from pulling the entire table.
    let limit = q.limit.unwrap_or(DEFAULT_TRIGGERS_LIMIT);
    if !(1..=MAX_TRIGGERS_LIMIT).contains(&limit) {
        return ApiError::bad_request(
            "invalid_pagination",
            format!("limit must be 1..={}", MAX_TRIGGERS_LIMIT),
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
            warn!(
                "Failed to resolve tenant database for '{}': {}",
                tenant_id, e
            );
            return ApiError::internal_logged("tenant database unavailable", &e).into_response();
        }
    };
    let dal = cloacina::dal::DAL::new(tenant_db);

    match dal.schedule().list(None, false, limit, offset).await {
        Ok(schedules) => {
            let items: Vec<TriggerScheduleSummary> = schedules
                .into_iter()
                .map(|s| TriggerScheduleSummary {
                    id: s.id.0.to_string(),
                    schedule_type: s.schedule_type,
                    workflow_name: s.workflow_name,
                    enabled: s.enabled.is_true(),
                    cron_expression: s.cron_expression,
                    trigger_name: s.trigger_name,
                    poll_interval_ms: s.poll_interval_ms.map(i64::from),
                    next_run_at: s.next_run_at.map(|t| t.0.to_rfc3339()),
                    last_run_at: s.last_run_at.map(|t| t.0.to_rfc3339()),
                    created_at: s.created_at.0.to_rfc3339(),
                    paused: s.paused.is_true(),
                    paused_at: s.paused_at.map(|t| t.0.to_rfc3339()),
                    last_poll_at: s.last_poll_at.map(|t| t.0.to_rfc3339()),
                    last_poll_error: s.last_poll_error,
                })
                .collect();
            // CLOACINA-T-0594 / API-03: unified `{items, total}` envelope.
            // tenant_id retained at the top level for backward compatibility
            // with operator dashboards that key off it.
            Json(TenantListResponse::new(tenant_id, items)).into_response()
        }
        Err(e) => {
            warn!("Failed to list triggers for tenant '{}': {}", tenant_id, e);
            ApiError::internal_logged("list triggers failed", &e).into_response()
        }
    }
}

/// GET /tenants/:tenant_id/triggers/:name: the details of a trigger, and its
/// recent executions. `name` is a schedule id, a trigger name or a workflow
/// name (see `find_schedule`).
///
/// CLOACINA-T-0579: the route uses the tenant's `Database`. A request for tenant
/// B with a trigger id of tenant A gets 404, because the row is not in the
/// schema of tenant B. No error code such as "not in your tenant" discloses
/// it. Closes SEC-02.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/triggers/{name}",
    summary = "Read a schedule",
    description = "The schedule and its recent executions. The path names the schedule by its id, which no other schedule shares, or by a trigger name or workflow name, which names the newest schedule that has it.",
    tag = "triggers",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Schedule id, trigger name or workflow name"),
    ),
    responses(
        (status = 200, description = "Trigger detail + recent executions", body = TriggerDetailResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Trigger not found. Codes: `trigger_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_trigger(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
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
    let dal = cloacina::dal::DAL::new(tenant_db);

    let found = match find_schedule(&dal, &name).await {
        Ok(found) => found,
        Err(e) => return ApiError::internal_logged("get trigger failed", &e).into_response(),
    };

    match found {
        Some(schedule) => {
            // Get recent executions for this schedule
            let executions = dal
                .schedule_execution()
                .list_by_schedule(schedule.id, 10, 0)
                .await
                .unwrap_or_default();

            let exec_items: Vec<TriggerExecution> = executions
                .into_iter()
                .map(|e| TriggerExecution {
                    id: e.id.0.to_string(),
                    scheduled_time: e.scheduled_time.map(|t| t.0.to_rfc3339()),
                    started_at: e.started_at.0.to_rfc3339(),
                    completed_at: e.completed_at.map(|t| t.0.to_rfc3339()),
                })
                .collect();

            Json(TriggerDetailResponse {
                tenant_id,
                schedule: TriggerScheduleInfo {
                    id: schedule.id.0.to_string(),
                    schedule_type: schedule.schedule_type,
                    workflow_name: schedule.workflow_name,
                    enabled: schedule.enabled.is_true(),
                    cron_expression: schedule.cron_expression,
                    trigger_name: schedule.trigger_name,
                    poll_interval_ms: schedule.poll_interval_ms.map(i64::from),
                    paused: schedule.paused.is_true(),
                    paused_at: schedule.paused_at.map(|t| t.0.to_rfc3339()),
                    last_poll_error: schedule.last_poll_error,
                },
                recent_executions: exec_items,
            })
            .into_response()
        }
        None => ApiError::not_found("trigger_not_found", format!("trigger '{}' not found", name))
            .into_response(),
    }
}

/// POST /tenants/:tenant_id/triggers/:name/pause: pauses a schedule
/// (CLOACINA-T-0749).
///
/// Finds the schedule by schedule id, trigger name or workflow name (as
/// `get_trigger` does), and marks it paused. The scheduler then stops firing
/// it. This works for `trigger` and `cron` schedules. Executions in flight
/// continue; this stops only new executions.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/triggers/{name}/pause",
    summary = "Pause a schedule",
    description = "The schedule stops firing until it is resumed.",
    tag = "triggers",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Schedule id, trigger name or workflow name"),
    ),
    responses(
        (status = 200, description = "Schedule paused", body = TriggerPauseResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Trigger not found. Codes: `trigger_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn pause_trigger(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    set_trigger_paused(state, _auth, tenant_id, name, true).await
}

/// POST /tenants/:tenant_id/triggers/:name/resume: resumes a paused schedule
/// (CLOACINA-T-0749). The schedule fires again. Its catch-up policy decides
/// about the fires that it missed during the pause.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/triggers/{name}/resume",
    summary = "Resume a schedule",
    description = "The schedule fires again. Its catch-up policy decides about the fires missed during the pause: with `skip` (the default) they start one run, with `run_all` each one starts its own.",
    tag = "triggers",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Schedule id, trigger name or workflow name"),
    ),
    responses(
        (status = 200, description = "Schedule resumed", body = TriggerPauseResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Trigger not found. Codes: `trigger_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn resume_trigger(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    set_trigger_paused(state, _auth, tenant_id, name, false).await
}

/// The shared pause and resume code of trigger and cron schedules.
// Cognitive complexity 28 (limit 25), 11 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn set_trigger_paused(
    state: AppState,
    _auth: AuthenticatedKey,
    tenant_id: String,
    name: String,
    pause: bool,
) -> axum::response::Response {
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

    let schedule = match find_schedule(&dal, &name).await {
        Ok(Some(s)) => s,
        Err(e) => {
            return ApiError::internal_logged("set trigger paused failed", &e).into_response();
        }
        Ok(None) => {
            return ApiError::not_found(
                "trigger_not_found",
                format!("trigger '{}' not found", name),
            )
            .into_response();
        }
    };

    let result = if pause {
        dal.schedule().pause(schedule.id).await
    } else {
        dal.schedule().resume(schedule.id).await
    };

    if result.is_ok() {
        if !pause {
            // The schedule can be due: the cron loop does not count it during
            // the pause, so it can sleep (CLOACINA-T-1712).
            wake_cron_scheduler(&state, &tenant_id, tenant_db).await;
        }
        let action = if pause {
            audit_record::actions::TRIGGER_PAUSE
        } else {
            audit_record::actions::TRIGGER_RESUME
        };
        audit_record::note(
            Some(&tenant_id),
            AuditEvent::ok(action, name.as_str())
                .detail(serde_json::json!({ "schedule_id": schedule.id.0.to_string() })),
        );
    }
    match result {
        Ok(()) => Json(TriggerPauseResponse {
            tenant_id,
            id: schedule.id.0.to_string(),
            name,
            status: if pause { "paused" } else { "resumed" }.to_string(),
            paused: pause,
        })
        .into_response(),
        Err(e) => {
            warn!(
                "Failed to {} trigger '{}' for tenant '{}': {}",
                if pause { "pause" } else { "resume" },
                name,
                tenant_id,
                e
            );
            ApiError::internal_logged("set trigger paused failed", &e).into_response()
        }
    }
}

/// POST /tenants/:tenant_id/triggers/:name/fire: fires a trigger by hand, to
/// each subscribed workflow (CLOACINA-T-0777). One operator action replaces a
/// run of each workflow by hand. The server merges an optional `event` into
/// the context of each fired workflow, with the trigger metadata. The started
/// executions have the mark `manual` (CLOACINA-T-0776). A paused workflow gets
/// no run, and the answer names it (CLOACINA-T-1711).
///
/// The answer also names each workflow that did not start, with the reason. A
/// fire that starts nothing is an error (CLOACINA-T-1721).
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/triggers/{name}/fire",
    summary = "Fire a trigger",
    description = "Runs every workflow subscribed to the trigger once. The optional `event` goes into the context of each run, with the trigger metadata. The runs are marked `manual`. A paused workflow does not run: `skipped_paused` names it. `not_started` names each other workflow that did not start, with the reason. A fire that starts no workflow is an error.",
    tag = "triggers",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Trigger name"),
    ),
    request_body = FireTriggerRequest,
    responses(
        (status = 200, description = "Trigger fired; fan-out result", body = FireTriggerResponse),
        (status = 400, description = "Event does not match the trigger's declared pass-through schema, or no workflow started and the start of one of them failed. Codes: `trigger_event_invalid`, `execution_failed`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The trigger drives no workflow: no `on = ..` schedule and no subscriber. Or no workflow started, because this server could not load them. Codes: `trigger_not_found`, `workflow_not_loaded`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "Every workflow of the trigger is paused. Codes: `workflow_paused`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
// Cognitive complexity 38 (limit 25), 24 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn fire_trigger(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<FireTriggerRequest>,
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

    // Fan-out set (CLOACINA-T-0777): every workflow subscribed to this trigger via
    // `#[workflow(triggers = […])]`. The schedules table carries only the
    // trigger's primary `on` workflow, so subscriptions — which may live in other
    // packages — are resolved from the registry's workflow metadata.
    let registry = {
        let storage = UnifiedRegistryStorage::new(tenant_db.clone());
        WorkflowRegistryImpl::new(storage, tenant_db.clone()).ok()
    };
    let mut subscribers: Vec<String> = match &registry {
        Some(r) => r.find_trigger_subscribers(&name).await.unwrap_or_default(),
        None => Vec::new(),
    };

    // CLOACINA-T-0929: a trigger declared with `on = "wf"` has its PRIMARY
    // workflow in the schedules row and possibly NO registry subscribers at
    // all — that shape previously 404'd here with a message about subscribers,
    // a concept the package never used. The fan-out set is the UNION of both
    // wiring shapes: the schedule's `on` workflow plus every
    // `#[workflow(triggers = [..])]` subscriber. (Same schedule resolution
    // pause/resume already use — they never had this bug.)
    {
        let dal = cloacina::dal::unified::DAL::new(tenant_db.clone());
        if let Ok(schedules) = dal.schedule().list(None, false, 1000, 0).await
            && let Some(primary) = schedules
                .into_iter()
                .find(|s| s.trigger_name.as_deref() == Some(&name))
            && !subscribers.contains(&primary.workflow_name)
        {
            subscribers.push(primary.workflow_name);
        }
    }

    if subscribers.is_empty() {
        return ApiError::not_found(
            "trigger_not_found",
            format!(
                "trigger '{}' drives no workflows (neither an `on = ..` schedule \
                 nor any `#[workflow(triggers = [..])]` subscribers)",
                name
            ),
        )
        .into_response();
    }

    let paused = paused_among(&tenant_db, &subscribers).await;
    if paused.len() == subscribers.len() {
        return ApiError::new(
            StatusCode::CONFLICT,
            "workflow_paused",
            format!(
                "every workflow of trigger '{}' is paused ({}); resume one before firing",
                name,
                paused.join(", ")
            ),
        )
        .into_response();
    }

    // CLOACINA-T-0777 P2: validate the pushed event against the trigger's effective
    // pass-through schema — the union of its subscribers' declared params. An
    // untyped trigger (no subscriber declares params) accepts a free-form event.
    if body.event.is_some()
        && let Some(r) = &registry
    {
        let slots = trigger_declared_slots(r, &subscribers).await;
        if !slots.is_empty() {
            let errors =
                validate_declared_params(&slots, body.event.as_ref().and_then(|v| v.as_object()));
            if !errors.is_empty() {
                return ApiError::bad_request(
                    "trigger_event_invalid",
                    format!("invalid trigger event: {}", errors.join("; ")),
                )
                .into_response();
            }
        }
    }

    // Resolve the runner (public reuses the global runner; see execute_workflow).
    let tenant_runner = if tenant_id == "public" {
        state.runner.clone()
    } else {
        match state
            .tenant_runners
            .get_or_create(&tenant_id, tenant_db)
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return ApiError::internal_logged("tenant runner unavailable", &e).into_response();
            }
        }
    };

    let triggered_at = chrono::Utc::now().to_rfc3339();
    let mut executions: Vec<FiredExecution> = Vec::with_capacity(subscribers.len());
    let mut not_started: Vec<NotStartedWorkflow> = Vec::new();
    for workflow_name in subscribers.iter().filter(|w| !paused.contains(w)) {
        let mut context = cloacina::Context::new();
        let _ = context.insert("trigger_name".to_string(), serde_json::json!(name));
        let _ = context.insert("triggered_at".to_string(), serde_json::json!(triggered_at));
        let _ = context.insert("manual_fire".to_string(), serde_json::json!(true));
        if let Some(serde_json::Value::Object(obj)) = &body.event {
            for (k, v) in obj {
                let _ = context.insert(k.clone(), v.clone());
            }
        }
        match start_fired(&tenant_runner, workflow_name, context).await {
            Ok((execution_id, priority)) => {
                let priority_notice =
                    crate::priority_authority::run_notice(&state.database, &tenant_id, priority)
                        .await;
                if let Some(notice) = &priority_notice {
                    warn!(
                        tenant = %tenant_id,
                        trigger = %name,
                        workflow = %workflow_name,
                        "priority lowered: {notice}"
                    );
                }
                // Mark the run as a manual operator intervention (CLOACINA-T-0776).
                if let Ok(db) = state
                    .tenant_databases
                    .resolve(&tenant_id, &state.database)
                    .await
                {
                    let _ = cloacina::dal::DAL::new(db)
                        .workflow_execution()
                        .set_trigger_origin(UniversalUuid::from(execution_id), "manual")
                        .await;
                }
                executions.push(FiredExecution {
                    workflow_name: workflow_name.clone(),
                    execution_id: execution_id.to_string(),
                    priority_notice,
                });
            }
            Err(refused) => {
                warn!(
                    "trigger '{}' fan-out: workflow '{}' did not start: {}",
                    name, workflow_name, refused.error
                );
                not_started.push(refused);
            }
        }
    }

    if executions.is_empty() {
        return nothing_started(&name, &paused, &not_started).into_response();
    }
    let ids: Vec<&str> = executions.iter().map(|e| e.execution_id.as_str()).collect();
    let mut detail = serde_json::json!({ "execution_ids": ids });
    let notices: serde_json::Map<String, serde_json::Value> = executions
        .iter()
        .filter_map(|e| Some((e.workflow_name.clone(), e.priority_notice.clone()?.into())))
        .collect();
    if !notices.is_empty() {
        detail["priority_lowered"] = true.into();
        detail["priority_notices"] = notices.into();
    }
    audit_record::note(
        Some(&tenant_id),
        AuditEvent::ok(audit_record::actions::TRIGGER_FIRE, name.as_str()).detail(detail),
    );
    Json(FireTriggerResponse {
        tenant_id,
        trigger: name,
        fired: executions.len() as u32,
        executions,
        skipped_paused: paused,
        not_started,
    })
    .into_response()
}

/// Starts the run of one workflow of a fire by hand, and gives the id of its
/// execution and its priority. The error names the workflow and the reason, with the code that
/// the execute route has for it (CLOACINA-T-1721).
async fn start_fired(
    runner: &cloacina::DefaultRunner,
    workflow_name: &str,
    context: cloacina::Context<serde_json::Value>,
) -> Result<(uuid::Uuid, cloacina_api_types::PriorityGrant), NotStartedWorkflow> {
    let refused = |code: &str, error: String| NotStartedWorkflow {
        workflow_name: workflow_name.to_string(),
        code: code.to_string(),
        error,
    };
    let not_loaded = || {
        refused(
            NOT_LOADED,
            format!("workflow '{workflow_name}' is not loaded on this server"),
        )
    };
    // CLOACINA-T-1312: a subscriber this replica has not loaded yet is
    // loaded now, from its stored document, before its run is asked for.
    if !crate::package_load::workflow_loaded(runner, workflow_name).await {
        return Err(not_loaded());
    }
    let priority = cloacina::execution_planner::RunPriority::default();
    match runner
        .execute_async_with_priority(workflow_name, context, priority)
        .await
    {
        Ok((execution, priority)) => Ok((execution.execution_id, priority)),
        // Unloaded since the check.
        Err(WorkflowExecutionError::WorkflowNotFound { .. }) => Err(not_loaded()),
        Err(e) => Err(refused(START_FAILED, e.to_string())),
    }
}

/// The answer of a fire by hand that started no run (CLOACINA-T-1721). Its
/// message names each workflow of the trigger. The codes are those of the
/// execute route. `execution_failed` says that the start of one of them
/// failed. `workflow_not_loaded` says that this server has none of them.
fn nothing_started(name: &str, paused: &[String], not_started: &[NotStartedWorkflow]) -> ApiError {
    let mut reasons: Vec<String> = not_started
        .iter()
        .map(|w| format!("{}: {}", w.workflow_name, w.error))
        .collect();
    reasons.extend(
        paused
            .iter()
            .map(|w| format!("{w}: the workflow is paused")),
    );
    let message = format!(
        "no workflow of trigger '{}' started ({})",
        name,
        reasons.join("; ")
    );
    if not_started.iter().any(|w| w.code == START_FAILED) {
        ApiError::bad_request(START_FAILED, message)
    } else {
        ApiError::not_found(NOT_LOADED, message)
    }
}

/// The workflows of `workflows` that an operator paused (CLOACINA-T-1711). A
/// lookup that fails gives none, as for the execute route.
async fn paused_among(tenant_db: &cloacina::Database, workflows: &[String]) -> Vec<String> {
    let dal = cloacina::dal::DAL::new(tenant_db.clone());
    match dal.workflow_packages().paused_workflow_names().await {
        Ok(paused) => workflows
            .iter()
            .filter(|w| paused.contains(w))
            .cloned()
            .collect(),
        Err(e) => {
            warn!("paused-check failed for a trigger fire: {}", e);
            Vec::new()
        }
    }
}

/// The union of the declared params of the workflows that subscribe to a
/// trigger: the effective pass-through schema of the trigger (CLOACINA-T-0777
/// P2). The function removes duplicates by slot name (the first subscriber
/// wins). A workflow whose params the function cannot resolve adds nothing.
/// Thus the result is best effort.
async fn trigger_declared_slots(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    workflows: &[String],
) -> Vec<InputSlot> {
    let mut seen = std::collections::HashSet::new();
    let mut slots: Vec<InputSlot> = Vec::new();
    for wf in workflows {
        if let Ok(params) = registry.get_workflow_declared_params(wf).await {
            for slot in params {
                if seen.insert(slot.name.clone()) {
                    slots.push(slot);
                }
            }
        }
    }
    slots
}

/// GET /tenants/:tenant_id/triggers/:name/interface: the declared pass-through
/// schema of the trigger (CLOACINA-T-0777 P2). It is the union of the declared
/// params of each workflow that subscribes to this trigger. Empty `slots`
/// means a trigger with no types (free-form event). The same slots back the
/// validation in `fire_trigger`. The UI builds a typed fire form from them.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/triggers/{name}/interface",
    summary = "Read the input interface of a trigger",
    description = "The union of the declared params of every workflow subscribed to the trigger. An empty `slots` list means the trigger takes a free-form event.",
    tag = "triggers",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Trigger name"),
    ),
    responses(
        (status = 200, description = "Trigger pass-through interface", body = DeclaredSurface),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_trigger_interface(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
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

    // Subscribers = workflows that list this trigger in `#[workflow(triggers=[…])]`
    // (CLOACINA-T-0777), the same fan-out set `fire_trigger` uses.
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let slots = match WorkflowRegistryImpl::new(storage, tenant_db) {
        Ok(registry) => {
            let workflows = registry
                .find_trigger_subscribers(&name)
                .await
                .unwrap_or_default();
            trigger_declared_slots(&registry, &workflows).await
        }
        Err(_) => Vec::new(),
    };

    Json(DeclaredSurface {
        kind: "trigger".to_string(),
        name,
        slots,
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(workflow: &str, code: &str, error: &str) -> NotStartedWorkflow {
        NotStartedWorkflow {
            workflow_name: workflow.to_string(),
            code: code.to_string(),
            error: error.to_string(),
        }
    }

    /// One start that failed gives its code, also next to a workflow that this
    /// server does not have. The message names each workflow and its reason.
    #[tokio::test]
    async fn a_fire_whose_starts_failed_says_execution_failed() {
        let answer = nothing_started(
            "hook",
            &["held".to_string()],
            &[
                refused("absent", NOT_LOADED, "not here"),
                refused("broken", START_FAILED, "no slot"),
            ],
        )
        .into_response();
        assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .expect("body");
        let body: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(body["code"], "execution_failed", "{body}");
        assert_eq!(
            body["error"],
            "no workflow of trigger 'hook' started (absent: not here; broken: no slot; \
             held: the workflow is paused)",
            "{body}"
        );
    }
}
