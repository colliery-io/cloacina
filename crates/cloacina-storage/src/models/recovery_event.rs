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

//! Recovery Event Model
//!
//! This module defines domain structures and types for tracking recovery events.
//! These are API-level types. The DAL models in `dal::unified::models` do the
//! database storage on both backends.

use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use serde::{Deserialize, Serialize};

/// Represents a recovery event record (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
pub struct RecoveryEvent {
    /// The id of the recovery event row.
    pub id: UniversalUuid,
    /// The id of the workflow execution of the event.
    pub workflow_execution_id: UniversalUuid,
    /// The id of the task execution, when the event is about one task.
    pub task_execution_id: Option<UniversalUuid>,
    /// The kind of recovery as text, for example `task_reset`.
    pub recovery_type: String,
    /// The time of the recovery. The DAL sets it to the time of the insert.
    pub recovered_at: UniversalTimestamp,
    /// More data about the recovery, as JSON text.
    pub details: Option<String>,
    /// The time of the creation of the row.
    pub created_at: UniversalTimestamp,
    /// The time of the last update of the row.
    pub updated_at: UniversalTimestamp,
}

/// Structure for creating new recovery event records (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
pub struct NewRecoveryEvent {
    /// The id of the workflow execution of the event.
    pub workflow_execution_id: UniversalUuid,
    /// The id of the task execution, when the event is about one task.
    pub task_execution_id: Option<UniversalUuid>,
    /// The kind of recovery as text, for example `task_reset`.
    pub recovery_type: String,
    /// More data about the recovery, as JSON text. The PostgreSQL schema
    /// rejects text that is not JSON.
    pub details: Option<String>,
}

/// Enumeration of possible recovery types in the system.
#[derive(Debug, Clone)]
pub enum RecoveryType {
    /// A task reset. Its text form is `task_reset`.
    TaskReset,
    /// A task that the recovery abandons. Its text form is `task_abandoned`.
    TaskAbandoned,
    /// A failed workflow. Its text form is `workflow_failed`.
    WorkflowFailed,
    /// A workflow that is not available. Its text form is
    /// `workflow_unavailable`.
    WorkflowUnavailable,
}

impl RecoveryType {
    /// Returns the text form of the recovery type, for the `recovery_type`
    /// column.
    pub fn as_str(&self) -> &'static str {
        match self {
            RecoveryType::TaskReset => "task_reset",
            RecoveryType::TaskAbandoned => "task_abandoned",
            RecoveryType::WorkflowFailed => "workflow_failed",
            RecoveryType::WorkflowUnavailable => "workflow_unavailable",
        }
    }
}

impl From<RecoveryType> for String {
    fn from(recovery_type: RecoveryType) -> Self {
        recovery_type.as_str().to_string()
    }
}
