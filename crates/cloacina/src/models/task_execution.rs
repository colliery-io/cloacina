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

//! Task Execution Model
//!
//! This module defines the domain structures of task executions.
//! These are API-level types. The backend models of the DAL hold the rows.

use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use serde::{Deserialize, Serialize};

/// A task execution record (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskExecution {
    /// The id of the task execution row.
    pub id: UniversalUuid,
    /// The id of the workflow execution of the task.
    pub workflow_execution_id: UniversalUuid,
    /// The full name of the task.
    pub task_name: String,
    /// The status as text, for example `Ready`, `Running`, `Completed` or `Failed`.
    pub status: String,
    /// The time at which the task started, when it did.
    pub started_at: Option<UniversalTimestamp>,
    /// The time at which the task ended, when it did.
    pub completed_at: Option<UniversalTimestamp>,
    /// The number of the current attempt, from 1.
    pub attempt: i32,
    /// The most attempts that the task may make.
    pub max_attempts: i32,
    /// The error details of the task, when it failed.
    pub error_details: Option<String>,
    /// The trigger rules of the task, as JSON text, for example
    /// `{"type":"Always"}`.
    pub trigger_rules: String,
    /// The configuration of the task, as JSON text.
    pub task_configuration: String,
    /// The time at which the next retry is due, when the task waits for one.
    pub retry_at: Option<UniversalTimestamp>,
    /// The text of the last error of the task.
    pub last_error: Option<String>,
    /// The number of recovery attempts of the task.
    pub recovery_attempts: i32,
    /// The time of the last recovery of the task.
    pub last_recovery_at: Option<UniversalTimestamp>,
    /// The sub-status of a running task: `Active`, `Deferred`, or `None`.
    pub sub_status: Option<String>,
    /// The id of the runner that holds the claim of the task, when one does.
    pub claimed_by: Option<UniversalUuid>,
    /// The time of the last heartbeat of the claim.
    pub heartbeat_at: Option<UniversalTimestamp>,
    /// The time from which the task waits for capacity (CLOACINA-T-1036).
    /// Set when the task becomes `Ready`; a retry gets its due time, so a
    /// retry in backoff has a value in the future. When the fleet puts a
    /// dispatch off for capacity, the value does not move. `None` once the task starts or
    /// ends.
    #[serde(default)]
    pub waiting_since: Option<UniversalTimestamp>,
    /// The time of the first dispatch of this attempt that an agent refused
    /// because it could not fetch the package artifact (CLOACINA-T-1064).
    /// The later refusals of the attempt keep it. `None` when the attempt has
    /// no such refusal. A new retry clears it.
    #[serde(default)]
    pub artifact_fetch_wait_since: Option<UniversalTimestamp>,
    /// The agent pool the task runs in on a fleet (CLOACINA-T-1027). `None`
    /// means the pool `default`.
    #[serde(default)]
    pub pool: Option<String>,
    /// The task's CPU request in millicores (CLOACINA-T-1027). `None` = none.
    #[serde(default)]
    pub cpu_request_millis: Option<i64>,
    /// The task's memory request in bytes (CLOACINA-T-1027). `None` = none.
    #[serde(default)]
    pub memory_request_bytes: Option<i64>,
    /// The agent the fleet placed the task on, while the dispatch holds its
    /// claim (CLOACINA-T-1027). `None` when the task is on no agent.
    #[serde(default)]
    pub fleet_agent_id: Option<String>,
    /// The `dispatch_id` of the fleet dispatch the task is in, while the
    /// dispatch holds its claim (CLOACINA-T-1084). `None` when the task is in
    /// no fleet dispatch.
    #[serde(default)]
    pub fleet_dispatch_id: Option<String>,
    /// The `delivery_outbox` row (admin schema) of that dispatch's work
    /// packet (CLOACINA-T-1084).
    #[serde(default)]
    pub fleet_packet_row_id: Option<i64>,
    /// The time of the creation of the row.
    pub created_at: UniversalTimestamp,
    /// The time of the last update of the row.
    pub updated_at: UniversalTimestamp,
    /// The priority of the task's workflow, as given: 0 (the highest) to 10
    /// (CLOACINA-T-1045). The fleet orders waiting work by this, then by
    /// `task_priority`, then by `waiting_since`.
    #[serde(default = "default_priority")]
    pub workflow_priority: i32,
    /// The task's own priority, as given (CLOACINA-T-1045). A task that
    /// declares none has its workflow's.
    #[serde(default = "default_priority")]
    pub task_priority: i32,
    /// The runner whose claim the fleet dispatch holds (CLOACINA-T-1136). A replica takes over the wait of a stale dispatch
    /// only while this equals `claimed_by`. `None` on a row of the previous
    /// release, or in no fleet dispatch.
    #[serde(default)]
    pub fleet_dispatch_claimed_by: Option<UniversalUuid>,
    /// The priority the task declares, as asked, before the limit of its
    /// package (CLOACINA-T-1123). `None`: the task declares none and takes
    /// its workflow's.
    #[serde(default)]
    pub task_priority_asked: Option<i32>,
    /// Why the task waits, as a short code (CLOACINA-T-1148), for example
    /// `no_capacity`. The fleet sets it when it puts the task off. It is `None`
    /// when the task does not wait, after placement or start, and after the end.
    #[serde(default)]
    pub wait_reason: Option<String>,
    /// The wait reason in words (CLOACINA-T-1148).
    #[serde(default)]
    pub wait_message: Option<String>,
}

fn default_priority() -> i32 {
    i32::from(cloacina_api_types::DEFAULT_PRIORITY)
}

/// The data of a new task execution (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewTaskExecution {
    /// The id of the workflow execution of the task.
    pub workflow_execution_id: UniversalUuid,
    /// The full name of the task.
    pub task_name: String,
    /// The first status as text, for example `NotStarted`.
    pub status: String,
    /// The number of the first attempt, usually 1.
    pub attempt: i32,
    /// The most attempts that the task may make.
    pub max_attempts: i32,
    /// The trigger rules of the task, as JSON text.
    pub trigger_rules: String,
    /// The configuration of the task, as JSON text.
    pub task_configuration: String,
}
