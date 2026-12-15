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

//! Backfill types.
//!
//! A *backfill* is a bounded second schedule for one workflow. It runs the
//! workflow once for each fire time of a cron expression from `start` to
//! `end`, oldest first. It has its own limit on active executions. Each fire
//! time is one interval: it ends at the fire time and starts at the fire time
//! before it. Each execution gets `interval_start`, `interval_end` and
//! `backfill_id` in its context.

use serde::{Deserialize, Serialize};

/// Body for `POST /tenants/{tenant_id}/workflows/{name}/backfills`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateBackfillRequest {
    /// Cron expression that gives the intervals. Without it, the backfill
    /// uses the expression and timezone of the cron schedule of the workflow,
    /// when the workflow has exactly one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// IANA timezone for `cron`. Defaults to `UTC` when the request has
    /// `cron`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Start of the range, an RFC 3339 timestamp. The backfill takes each
    /// fire time `F` of the expression with `start <= F <= end`.
    pub start: String,
    /// End of the range, an RFC 3339 timestamp. For one interval, set
    /// `start` and `end` to its fire time.
    pub end: String,
    /// The most executions of this backfill that may be active at once, 1 or
    /// more. Defaults to 1. The limit is apart from the limit of any other
    /// schedule of the workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(minimum = 1))]
    pub max_active_runs: Option<u32>,
    /// Parameter values for each execution. The server validates them
    /// against the `params(...)` slots that the workflow declares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
    /// The workflow priority of each execution, 0 (the highest) to 10.
    /// The server holds each execution to the limit of the creator when it
    /// starts. It does not refuse a priority above the limit. Not set: the
    /// priority that the workflow declares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(minimum = 0, maximum = 10))]
    pub priority: Option<u8>,
}

/// Body for `POST /tenants/{tenant_id}/workflows/{name}/backfills/{id}/retry`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RetryBackfillRequest {
    /// The limit on active executions of the new backfill. Defaults to the
    /// limit of the backfill that this request retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(minimum = 1))]
    pub max_active_runs: Option<u32>,
}

/// How far a backfill is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct BackfillProgress {
    /// Intervals in the backfill.
    pub total: u64,
    /// Intervals whose execution ended `Completed`. The server counts them
    /// from the execution history, so it does not count an execution that
    /// retention deleted.
    pub completed: u64,
    /// Intervals whose execution ended `Failed` or `Cancelled`, or that could
    /// not start. The server counts them from the execution history, like
    /// `completed`.
    pub failed: u64,
    /// Intervals whose execution has not ended.
    pub running: u64,
    /// Intervals with no execution yet.
    pub remaining: u64,
    /// The position: the end of the last interval that got an execution.
    /// RFC 3339. Absent before the first execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_interval_end: Option<String>,
    /// The end of the next interval to get an execution. RFC 3339. Absent
    /// when no interval remains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_interval_end: Option<String>,
}

/// One backfill: a row in the list, and the response of create, cancel and
/// retry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct BackfillSummary {
    /// Backfill id (a UUID). Each execution has it in its context as
    /// `backfill_id`.
    pub id: String,
    /// The name of the workflow that the backfill runs.
    pub workflow_name: String,
    /// The cron expression that gives the intervals of the backfill.
    pub cron_expression: String,
    /// The IANA timezone of `cron_expression`.
    pub timezone: String,
    /// Start of the range, RFC 3339.
    pub start: String,
    /// End of the range, RFC 3339.
    pub end: String,
    /// The limit on active executions of this backfill.
    pub max_active_runs: u32,
    /// Parameter values for each execution, as the server stores them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
    /// `running`, `paused`, `completed` or `cancelled`. `completed` means
    /// that each interval got an execution and each execution ended. See
    /// `progress.failed` for the executions that failed.
    pub status: String,
    /// How many intervals the backfill has, and how far it got.
    pub progress: BackfillProgress,
    /// The id of the backfill whose failed intervals this one runs again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<String>,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// The priority that the backfill asks for, and the one that its
    /// executions get now. The server holds it to the limit of the creator at
    /// this time. Absent for a backfill that has no priority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<crate::priority::PriorityGrant>,
    /// Present when `given` is lower than `asked`. It says what the caller
    /// asked for, what the server gives, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_notice: Option<String>,
}

/// One failed interval of a backfill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct BackfillFailedInterval {
    /// RFC 3339 timestamp.
    pub interval_start: String,
    /// RFC 3339 timestamp: the fire time of the interval.
    pub interval_end: String,
    /// The workflow execution of the interval. Absent when no execution
    /// started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    /// `Failed`, `Cancelled`, or `NotStarted` when no execution could start.
    pub status: String,
}

/// Response of `GET /tenants/{tenant_id}/workflows/{name}/backfills/{id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct BackfillDetail {
    /// The backfill.
    pub backfill: BackfillSummary,
    /// The failed intervals, oldest first, at most 1000.
    pub failed_intervals: Vec<BackfillFailedInterval>,
    /// True when the backfill has more failed intervals than the list holds.
    pub failed_intervals_truncated: bool,
}

/// Query string for the backfill list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema, utoipa::IntoParams))]
#[cfg_attr(feature = "openapi", into_params(parameter_in = Query))]
pub struct ListBackfillsQuery {
    /// The largest number of rows to give, from 1 to 1000. The default is 100.
    pub limit: Option<i64>,
    /// The number of rows to skip before the first row. The default is 0.
    pub offset: Option<i64>,
}
