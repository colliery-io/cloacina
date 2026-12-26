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

//! Workflow Execution Models
//!
//! This module defines the domain types of workflow executions.
//! These are API-level types. The DAL models in `dal::unified::models` do the
//! database storage on both backends.

use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use serde::{Deserialize, Serialize};

/// Represents a workflow execution record (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowExecutionRecord {
    /// The id of the workflow execution row.
    pub id: UniversalUuid,
    /// The name of the workflow.
    pub workflow_name: String,
    /// The version of the workflow.
    pub workflow_version: String,
    /// The status of the execution as text.
    pub status: String,
    /// The id of the context row of the execution, when it has one.
    pub context_id: Option<UniversalUuid>,
    /// The time at which the execution started.
    pub started_at: UniversalTimestamp,
    /// The time at which the execution ended, when it did.
    pub completed_at: Option<UniversalTimestamp>,
    /// The error details of the execution, when it failed.
    pub error_details: Option<String>,
    /// The number of recovery attempts of the execution.
    pub recovery_attempts: i32,
    /// The time of the last recovery of the execution.
    pub last_recovery_at: Option<UniversalTimestamp>,
    /// The time of the pause, when the execution has one.
    pub paused_at: Option<UniversalTimestamp>,
    /// The reason for the pause, when the execution has one.
    pub pause_reason: Option<String>,
    /// The time of the creation of the row.
    pub created_at: UniversalTimestamp,
    /// The time of the last update of the row.
    pub updated_at: UniversalTimestamp,
    /// What started this execution (CLOACINA-T-0776). It is `Some("manual")`
    /// when an operator starts it through the REST execute or trigger-fire
    /// endpoint. It is `None` for cron, trigger and reactor executions, and
    /// on rows from before the column.
    pub trigger_origin: Option<String>,
    /// The workflow priority that the caller asks for (CLOACINA-T-1045). The
    /// run request, the schedule, or the declaration of the workflow gives
    /// it. `None` on a row from before the column.
    #[serde(default)]
    pub priority_asked: Option<i32>,
    /// The workflow priority the execution runs at: the asked one, held to
    /// the limit of who asked. 0 is the highest, 10 the lowest.
    #[serde(default = "default_priority")]
    pub priority: i32,
}

fn default_priority() -> i32 {
    i32::from(cloacina_api_types::DEFAULT_PRIORITY)
}

/// Structure for creating new workflow executions (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewWorkflowExecution {
    /// The name of the workflow.
    pub workflow_name: String,
    /// The version of the workflow.
    pub workflow_version: String,
    /// The first status of the execution as text.
    pub status: String,
    /// The id of the context row of the execution, when it has one.
    pub context_id: Option<UniversalUuid>,
}
