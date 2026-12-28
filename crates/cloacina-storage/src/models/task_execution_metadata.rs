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

//! Task Execution Metadata Module
//!
//! This module defines domain structures for task execution metadata.
//! These are API-level types. The DAL models in `dal::unified::models` do the
//! database storage on both backends.

use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use serde::{Deserialize, Serialize};

/// Represents a task execution metadata record (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskExecutionMetadata {
    /// The id of the metadata row.
    pub id: UniversalUuid,
    /// The id of the task execution of this row.
    pub task_execution_id: UniversalUuid,
    /// The id of the workflow execution of the task.
    pub workflow_execution_id: UniversalUuid,
    /// The full name of the task.
    pub task_name: String,
    /// The id of the context row of the task, when it has one.
    pub context_id: Option<UniversalUuid>,
    /// The serialized size in bytes of the context the task returned
    /// (CLOACINA-T-1047). `None` for a row written before the column existed.
    pub context_size_bytes: Option<i64>,
    /// The time of the creation of the row.
    pub created_at: UniversalTimestamp,
    /// The time of the last update of the row.
    pub updated_at: UniversalTimestamp,
}

/// Structure for creating new task execution metadata (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewTaskExecutionMetadata {
    /// The id of the task execution of this row.
    pub task_execution_id: UniversalUuid,
    /// The id of the workflow execution of the task.
    pub workflow_execution_id: UniversalUuid,
    /// The full name of the task.
    pub task_name: String,
    /// The id of the context row of the task, when it has one.
    pub context_id: Option<UniversalUuid>,
    /// The serialized size in bytes of the context (CLOACINA-T-1047).
    pub context_size_bytes: Option<i64>,
}
