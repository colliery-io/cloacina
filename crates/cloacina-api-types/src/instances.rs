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

//! Named workflow-instance types.
//!
//! An *instance* is a persistent, named binding of a workflow to a set of
//! parameter values, optionally on a cron schedule. The engine for it came in
//! COLLIERY-I-0115. `schedules` rows carry `params` JSON and `instance_name`. At fire
//! time, the merge gives the bound params as top-level context keys. These
//! types are the server routes for instances.

use serde::{Deserialize, Serialize};

/// Body for `POST /tenants/{tenant_id}/workflows/{name}/instances`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateInstanceRequest {
    /// Instance name, unique per `(workflow_name, instance_name)` within the
    /// tenant.
    pub instance_name: String,
    /// Parameter values bound to this instance. The server validates them
    /// against the `params(...)` slots that the workflow declares.
    #[serde(default)]
    pub params: Option<serde_json::Value>,
    /// Cron expression. Without it, the server creates the instance
    /// **unscheduled**: a durable named param binding that never fires on its
    /// own.
    #[serde(default)]
    pub cron: Option<String>,
    /// IANA timezone for `cron`. Defaults to `UTC`.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Whether the schedule is on when the server creates it. Defaults to
    /// `true`.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// What the schedule does with the fire times that it missed while no
    /// scheduler ran. `skip` (the default) fires once. `run_all` fires each of
    /// them, oldest first. Needs `cron`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catchup_policy: Option<String>,
    /// The most executions of this schedule that may be active at once, 1 or
    /// more. At the limit, the scheduler starts no new execution and leaves
    /// the schedule due. Without it, a `run_all` schedule runs one fire at a
    /// time, and a `skip` schedule has no limit. Needs `cron`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(minimum = 1))]
    pub max_active_runs: Option<u32>,
    /// The workflow priority of each fire, 0 (the highest) to 10.
    /// The server holds each fire to the limit of the creator at the time of
    /// the fire. It does not refuse a priority above the limit. Not set: the
    /// priority that the workflow declares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(minimum = 0, maximum = 10))]
    pub priority: Option<u8>,
}

/// One row in the instance list, and the body of a single-instance GET.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowInstanceSummary {
    /// Underlying schedule UUID.
    pub id: String,
    /// The name of the workflow that the instance runs.
    pub workflow_name: String,
    /// The name of the instance, unique for each workflow in the tenant.
    pub instance_name: String,
    /// Bound parameter values, as the server stores them.
    pub params: Option<serde_json::Value>,
    /// The cron expression of the instance. `null` for an instance with no
    /// schedule.
    pub cron_expression: Option<String>,
    /// The IANA timezone of `cron_expression`. `null` for an instance with no
    /// schedule.
    pub timezone: Option<String>,
    /// `skip` or `run_all`. Absent in a response from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catchup_policy: Option<String>,
    /// The declared limit on active executions. Absent when the instance
    /// declares none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_runs: Option<u32>,
    /// `false` when the schedule is off. The scheduler does not fire a schedule
    /// that is off.
    pub enabled: bool,
    /// True when an operator paused the schedule (not the same as `enabled`).
    #[serde(default)]
    pub paused: bool,
    /// RFC 3339 timestamp.
    pub next_run_at: Option<String>,
    /// RFC 3339 timestamp.
    pub last_run_at: Option<String>,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// The priority that the instance asks for, and the one that its fires
    /// get now. The server holds it to the limit of the creator at this time.
    /// Absent for an instance that has no priority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<crate::priority::PriorityGrant>,
    /// Present when `given` is lower than `asked`. It says what the caller
    /// asked for, what the server gives, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_notice: Option<String>,
}

/// Response for a delete.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DeleteInstanceResponse {
    /// The tenant of the instance.
    pub tenant_id: String,
    /// The name of the workflow of the instance.
    pub workflow_name: String,
    /// The name of the instance that the call deleted.
    pub instance_name: String,
    /// `true` when the server deleted the instance.
    pub deleted: bool,
}

/// Query string for the instance list (pagination, matching the trigger list).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema, utoipa::IntoParams))]
#[cfg_attr(feature = "openapi", into_params(parameter_in = Query))]
pub struct ListInstancesQuery {
    /// The largest number of rows to give, from 1 to 1000. The default is 100.
    pub limit: Option<i64>,
    /// The number of rows to skip before the first row. The default is 0.
    pub offset: Option<i64>,
}
