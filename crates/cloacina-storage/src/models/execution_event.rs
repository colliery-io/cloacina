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

//! Execution Event Model
//!
//! This module defines the domain types of execution events. Execution events
//! are a full audit trail of the state transitions of tasks and workflows.
//! They help with debugging, compliance and replay.
//!
//! These are API-level types. Backend-specific models do the database storage.

use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use serde::{Deserialize, Serialize};

/// Represents an execution event record (domain type).
///
/// Execution events are append-only records of each state transition of tasks
/// and workflows. Each event holds the transition type, its context and its
/// order for replay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionEvent {
    /// Unique identifier for this event
    pub id: UniversalUuid,
    /// The workflow execution this event belongs to
    pub workflow_execution_id: UniversalUuid,
    /// The task execution this event relates to (None for workflow-level events)
    pub task_execution_id: Option<UniversalUuid>,
    /// The type of event (e.g., "task_created", "task_completed")
    pub event_type: String,
    /// JSON-encoded additional data for the event
    pub event_data: Option<String>,
    /// ID of the process that wrote this event (for distributed tracing).
    /// The event writers of this crate leave it `None`.
    pub worker_id: Option<String>,
    /// The time of the write of this event
    pub created_at: UniversalTimestamp,
    /// Sequence number that only goes up, for the order of events
    pub sequence_num: i64,
    /// CLOACINA-T-0583: id of the request that caused the event. The event
    /// writers of this crate leave it `None`.
    pub request_id: Option<UniversalUuid>,
    /// CLOACINA-T-0583: id of the runner instance that wrote the event. The
    /// event writers of this crate leave it `None`.
    pub runner_id: Option<UniversalUuid>,
    /// CLOACINA-T-0583: tenant scope. The event writers of this crate leave it
    /// `None`.
    pub tenant_id: Option<String>,
}

/// Structure for creating new execution event records (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[doc(hidden)] // Not API. Stays `pub`: the public `ExecutionEventDAL::create` takes it.
pub struct NewExecutionEvent {
    /// The workflow execution this event belongs to
    pub workflow_execution_id: UniversalUuid,
    /// The task execution this event relates to (None for workflow-level events)
    pub task_execution_id: Option<UniversalUuid>,
    /// The type of event
    pub event_type: String,
    /// JSON-encoded additional data for the event
    pub event_data: Option<String>,
    /// ID of the process that wrote this event
    pub worker_id: Option<String>,
    /// CLOACINA-T-0583: id of the request that caused the event.
    pub request_id: Option<UniversalUuid>,
    /// CLOACINA-T-0583: runner instance id.
    pub runner_id: Option<UniversalUuid>,
    /// CLOACINA-T-0583: tenant scope.
    pub tenant_id: Option<String>,
}

/// Enumeration of execution event types in the system.
///
/// These cover the full lifecycle of tasks and workflows. They show each
/// state transition of an execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExecutionEventType {
    // Task lifecycle events
    /// A new task execution record exists
    TaskCreated,
    /// Task transitioned to Ready status (eligible for claiming)
    TaskMarkedReady,
    /// A runner or an agent claimed the task
    TaskClaimed,
    /// Task execution started
    TaskStarted,
    /// The task waits for an external condition (deferred)
    TaskDeferred,
    /// Deferred task resumed execution
    TaskResumed,
    /// Task completed successfully
    TaskCompleted,
    /// Task failed with an error
    TaskFailed,
    /// Task scheduled for retry after failure
    TaskRetryScheduled,
    /// The task did not run: its trigger rules did not match (skipped)
    TaskSkipped,
    /// The task stopped for good: no retries left, or a manual cancel (abandoned)
    TaskAbandoned,
    /// Task was reset by recovery process
    TaskReset,

    // Workflow lifecycle events
    /// Workflow execution started
    WorkflowStarted,
    /// Workflow execution completed successfully
    WorkflowCompleted,
    /// Workflow execution failed
    WorkflowFailed,
    /// The workflow execution paused
    WorkflowPaused,
    /// The paused workflow execution resumed
    WorkflowResumed,
    /// A cancel stopped the workflow execution and its tasks that had not
    /// ended (CLOACINA-T-1166)
    WorkflowCancelled,
}

impl ExecutionEventType {
    /// Returns the string representation of the event type.
    pub fn as_str(&self) -> &'static str {
        match self {
            // Task events
            ExecutionEventType::TaskCreated => "task_created",
            ExecutionEventType::TaskMarkedReady => "task_marked_ready",
            ExecutionEventType::TaskClaimed => "task_claimed",
            ExecutionEventType::TaskStarted => "task_started",
            ExecutionEventType::TaskDeferred => "task_deferred",
            ExecutionEventType::TaskResumed => "task_resumed",
            ExecutionEventType::TaskCompleted => "task_completed",
            ExecutionEventType::TaskFailed => "task_failed",
            ExecutionEventType::TaskRetryScheduled => "task_retry_scheduled",
            ExecutionEventType::TaskSkipped => "task_skipped",
            ExecutionEventType::TaskAbandoned => "task_abandoned",
            ExecutionEventType::TaskReset => "task_reset",
            // Workflow events
            ExecutionEventType::WorkflowStarted => "workflow_started",
            ExecutionEventType::WorkflowCompleted => "workflow_completed",
            ExecutionEventType::WorkflowFailed => "workflow_failed",
            ExecutionEventType::WorkflowPaused => "workflow_paused",
            ExecutionEventType::WorkflowResumed => "workflow_resumed",
            ExecutionEventType::WorkflowCancelled => "workflow_cancelled",
        }
    }
}

impl From<ExecutionEventType> for String {
    fn from(event_type: ExecutionEventType) -> Self {
        event_type.as_str().to_string()
    }
}

impl std::fmt::Display for ExecutionEventType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
