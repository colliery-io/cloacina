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

//! Trigger schedule types: a read-only list of cron and trigger schedules.

use serde::{Deserialize, Serialize};

/// Query string for `GET /tenants/{tenant_id}/triggers`
/// (CLOACINA-T-0596 / API-10 pagination).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema, utoipa::IntoParams))]
#[cfg_attr(feature = "openapi", into_params(parameter_in = Query))]
pub struct ListTriggersQuery {
    /// The largest number of rows to give, from 1 to 1000. The default is 100.
    pub limit: Option<i64>,
    /// The number of rows to skip before the first row. The default is 0.
    pub offset: Option<i64>,
}

/// One row in the trigger list.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TriggerScheduleSummary {
    /// Schedule UUID. `GET /tenants/{tenant_id}/triggers/{name}` takes it as
    /// `name`.
    pub id: String,
    /// `cron` or `trigger`.
    pub schedule_type: String,
    /// The name of the workflow that the schedule starts.
    pub workflow_name: String,
    /// `false` when the schedule is off. The scheduler does not fire a schedule
    /// that is off.
    pub enabled: bool,
    /// The cron expression of a `cron` schedule. `None` for a `trigger`
    /// schedule.
    pub cron_expression: Option<String>,
    /// The name of the trigger of the schedule. `None` for a `cron` schedule
    /// that no named trigger declares.
    pub trigger_name: Option<String>,
    /// The poll interval in milliseconds of a `trigger` schedule. `None` for a
    /// `cron` schedule.
    pub poll_interval_ms: Option<i64>,
    /// RFC 3339 timestamp.
    pub next_run_at: Option<String>,
    /// RFC 3339 timestamp.
    pub last_run_at: Option<String>,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// True when an operator paused the schedule. The scheduler does not fire
    /// a paused schedule until an operator resumes it. It is not the same as
    /// `enabled`.
    #[serde(default)]
    pub paused: bool,
    /// RFC 3339 timestamp of the pause, if an operator paused the schedule.
    #[serde(default)]
    pub paused_at: Option<String>,
    /// RFC 3339 timestamp of the last poll of this trigger by the scheduler.
    /// Only for `trigger`-type schedules; `None` for cron, or before the first
    /// poll. The next poll is due `poll_interval_ms` after this.
    #[serde(default)]
    pub last_poll_at: Option<String>,
    /// Why the last poll of this trigger gave no answer. No agent of the
    /// tenant could take it, no answer came in time, the agent refused it, or
    /// the trigger returned an error. Nothing fired for that poll. `None`
    /// after a poll that answered fire or skip.
    #[serde(default)]
    pub last_poll_error: Option<String>,
}

/// Schedule fields in the trigger detail response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TriggerScheduleInfo {
    /// Schedule UUID.
    pub id: String,
    /// `cron` or `trigger`.
    pub schedule_type: String,
    /// The name of the workflow that the schedule starts.
    pub workflow_name: String,
    /// `false` when the schedule is off. The scheduler does not fire a schedule
    /// that is off.
    pub enabled: bool,
    /// The cron expression of a `cron` schedule. `None` for a `trigger`
    /// schedule.
    pub cron_expression: Option<String>,
    /// The name of the trigger of the schedule. `None` for a `cron` schedule
    /// that no named trigger declares.
    pub trigger_name: Option<String>,
    /// Poll interval in milliseconds for `trigger`-type schedules (the
    /// custom-poll cadence). `None` for cron schedules. The Triggers detail
    /// view uses it to show "polls every Ns".
    pub poll_interval_ms: Option<i64>,
    /// True when an operator paused the schedule.
    #[serde(default)]
    pub paused: bool,
    /// RFC 3339 timestamp of the pause, if an operator paused the schedule.
    #[serde(default)]
    pub paused_at: Option<String>,
    /// Why the last poll of this trigger gave no answer. No agent of the
    /// tenant could take it, no answer came in time, the agent refused it, or
    /// the trigger returned an error. Nothing fired for that poll. `None`
    /// after a poll that answered fire or skip.
    #[serde(default)]
    pub last_poll_error: Option<String>,
}

/// `POST /tenants/{tenant_id}/triggers/{name}/pause` and `/resume` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TriggerPauseResponse {
    /// The tenant of the schedule.
    pub tenant_id: String,
    /// Schedule UUID.
    pub id: String,
    /// The key in the request path (schedule id, trigger name or workflow
    /// name).
    pub name: String,
    /// `"paused"` or `"resumed"`.
    pub status: String,
    /// Current paused state after the operation.
    pub paused: bool,
}

/// `POST /tenants/{tenant_id}/triggers/{name}/fire` request.
/// Push an event to a trigger by hand. The trigger fans it out to each
/// subscribed workflow.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FireTriggerRequest {
    /// Optional typed event. The server validates it against the declared
    /// params of the trigger, and merges it into the context of each fired
    /// workflow. Omit it to fire with only the trigger metadata.
    #[serde(default)]
    pub event: Option<serde_json::Value>,
}

/// `POST /tenants/{tenant_id}/triggers/{name}/fire` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FireTriggerResponse {
    /// The tenant of the trigger.
    pub tenant_id: String,
    /// The name of the trigger that the server fired.
    pub trigger: String,
    /// How many workflows the server fired (the fan-out count). They are the
    /// `on = ..` workflow of the trigger and its subscribers, each once.
    pub fired: u32,
    /// The started executions: `(workflow_name, execution_id)`.
    pub executions: Vec<FiredExecution>,
    /// The paused workflows of the trigger, which the server did not start. An
    /// older server does not send the field.
    #[serde(default)]
    pub skipped_paused: Vec<String>,
    /// The other workflows of the trigger that did not start, each with the
    /// reason. An older server does not send the field.
    #[serde(default)]
    pub not_started: Vec<NotStartedWorkflow>,
}

/// One workflow that a manual trigger fire could not start.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct NotStartedWorkflow {
    /// The name of the workflow that did not start.
    pub workflow_name: String,
    /// The error code, as the execute route gives it: `workflow_not_loaded`
    /// or `execution_failed`.
    pub code: String,
    /// Why the workflow did not start.
    pub error: String,
}

/// One workflow that a manual trigger fire started.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FiredExecution {
    /// The name of the workflow that the fire started.
    pub workflow_name: String,
    /// The UUID of the execution that the fire started.
    pub execution_id: String,
    /// The sentence when the priority limit of the tenant holds the execution
    /// (CLOACINA-T-1813). An older server does not send the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_notice: Option<String>,
}

/// One row in `recent_executions` of the trigger detail response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TriggerExecution {
    /// Schedule-execution UUID.
    pub id: String,
    /// RFC 3339 timestamp.
    pub scheduled_time: Option<String>,
    /// RFC 3339 timestamp.
    pub started_at: String,
    /// RFC 3339 timestamp.
    pub completed_at: Option<String>,
}

/// `GET /tenants/{tenant_id}/triggers/{name}` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TriggerDetailResponse {
    /// The tenant of the schedule.
    pub tenant_id: String,
    /// The schedule.
    pub schedule: TriggerScheduleInfo,
    /// The last 10 executions of the schedule, at most.
    pub recent_executions: Vec<TriggerExecution>,
}
