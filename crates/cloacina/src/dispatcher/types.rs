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

//! Core types for the dispatcher system.
//!
//! This module defines the basic data structures that the scheduler uses to
//! dispatch tasks to the executors.

use crate::database::UniversalUuid;
use std::time::Duration;
use thiserror::Error;

/// The event that the scheduler sends when a task becomes ready to execute.
///
/// This event has all the data that identifies and routes a task.
/// The executor loads the context later, when the task executes.
#[derive(Debug, Clone)]
pub struct TaskReadyEvent {
    /// The unique identifier of this task execution
    pub task_execution_id: UniversalUuid,
    /// The ID of the parent workflow execution
    pub workflow_execution_id: UniversalUuid,
    /// The fully qualified task name (namespace::task)
    pub task_name: String,
    /// The current attempt number (starts at 1)
    pub attempt: i32,
    /// The turn of this dispatch among the dispatches of one scheduler pass
    /// (CLOACINA-T-1045). An executor calls [`Admission::release`] when it
    /// has decided whether the task gets a slot.
    pub admission: Admission,
}

impl TaskReadyEvent {
    /// Creates a new `TaskReadyEvent`.
    pub fn new(
        task_execution_id: UniversalUuid,
        workflow_execution_id: UniversalUuid,
        task_name: String,
        attempt: i32,
    ) -> Self {
        Self {
            task_execution_id,
            workflow_execution_id,
            task_name,
            attempt,
            admission: Admission::none(),
        }
    }

    /// The same event with a turn in the order of a scheduler pass.
    pub fn with_admission(mut self, admission: Admission) -> Self {
        self.admission = admission;
        self
    }
}

/// The turn of one dispatch in the order of a scheduler pass
/// (CLOACINA-T-1045).
///
/// The scheduler loop dispatches the waiting tasks in priority order. A
/// backend can dispatch them at the same time. Then each dispatch waits until
/// the dispatch before it decides about its slot. Thus the free slots go to
/// the tasks in that order. The executor releases the turn when it has
/// decided: the task has a slot, or it has none and waits. The end of the
/// dispatch also releases the turn.
///
/// A dispatch with no turn (`none`) releases nothing.
#[derive(Clone, Default)]
pub struct Admission {
    released: Option<std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>>>,
}

impl Admission {
    /// No turn: the dispatch is not in an ordered pass.
    pub fn none() -> Self {
        Self { released: None }
    }

    /// A turn, and the receiver that resolves when something releases the turn.
    pub fn new() -> (Self, tokio::sync::oneshot::Receiver<()>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (
            Self {
                released: Some(std::sync::Arc::new(std::sync::Mutex::new(Some(tx)))),
            },
            rx,
        )
    }

    /// Let the next dispatch of the pass decide. You can call it more than once.
    pub fn release(&self) {
        if let Some(released) = &self.released {
            let sender = released.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(sender) = sender {
                let _ = sender.send(());
            }
        }
    }
}

impl std::fmt::Debug for Admission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.released.is_some() {
            "Admission(turn)"
        } else {
            "Admission(none)"
        })
    }
}

/// The simple status of an execution result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionStatus {
    /// The task completed successfully
    Completed,
    /// The task failed
    Failed,
    /// The task must run again
    Retry,
    /// The executor skipped the task (e.g., another runner claimed it)
    Skipped,
}

/// The result that an executor gives for a task execution.
///
/// This structure has the outcome of a task execution: the final status,
/// the error message if there is one, and the duration.
#[derive(Debug)]
pub struct ExecutionResult {
    /// The task execution ID
    pub task_execution_id: UniversalUuid,
    /// The final execution status
    pub status: ExecutionStatus,
    /// The error message (if the task failed)
    pub error: Option<String>,
    /// The time that the task took to execute
    pub duration: Duration,
}

impl ExecutionResult {
    /// Creates a successful execution result.
    pub fn success(task_execution_id: UniversalUuid, duration: Duration) -> Self {
        Self {
            task_execution_id,
            status: ExecutionStatus::Completed,
            error: None,
            duration,
        }
    }

    /// Creates a failed execution result.
    pub fn failure(
        task_execution_id: UniversalUuid,
        error: impl Into<String>,
        duration: Duration,
    ) -> Self {
        Self {
            task_execution_id,
            status: ExecutionStatus::Failed,
            error: Some(error.into()),
            duration,
        }
    }

    /// Creates a skipped execution result (task claimed by another runner).
    pub fn skipped(task_execution_id: UniversalUuid) -> Self {
        Self {
            task_execution_id,
            status: ExecutionStatus::Skipped,
            error: None,
            duration: Duration::ZERO,
        }
    }

    /// Creates a retry execution result.
    pub fn retry(
        task_execution_id: UniversalUuid,
        error: impl Into<String>,
        duration: Duration,
    ) -> Self {
        Self {
            task_execution_id,
            status: ExecutionStatus::Retry,
            error: Some(error.into()),
            duration,
        }
    }
}

/// Metrics for monitoring executor performance.
#[derive(Debug, Clone, Default)]
pub struct ExecutorMetrics {
    /// Number of tasks currently executing
    pub active_tasks: usize,
    /// Maximum concurrent tasks allowed
    pub max_concurrent: usize,
    /// Total tasks executed since startup
    pub total_executed: u64,
    /// Total tasks that failed
    pub total_failed: u64,
    /// Mean duration in milliseconds of the task attempts that this executor
    /// finished since it started. It reads the durations that the histogram
    /// `cloacina_task_duration_seconds` records for this executor. 0 before
    /// the first attempt finishes.
    pub avg_duration_ms: u64,
}

impl ExecutorMetrics {
    /// Returns the current capacity (available slots).
    pub fn available_capacity(&self) -> usize {
        self.max_concurrent.saturating_sub(self.active_tasks)
    }
}

/// The errors that can occur during a dispatch.
#[derive(Debug, Error)]
pub enum DispatchError {
    /// The dispatcher has no executor under this key
    #[error("Executor not found: {0}")]
    ExecutorNotFound(String),

    /// The task execution failed
    #[error("Task execution failed: {0}")]
    ExecutionFailed(String),

    /// A database operation failed
    #[error("Database error: {0}")]
    DatabaseError(#[from] crate::error::ExecutorError),

    /// A context operation failed
    #[error("Context error: {0}")]
    ContextError(#[from] crate::error::ContextError),

    /// A validation error
    #[error("Validation error: {0}")]
    ValidationError(#[from] crate::error::ValidationError),

    /// The executor has no capacity
    #[error("Executor has no capacity: {0}")]
    NoCapacity(String),

    /// The dispatcher did not find the task
    #[error("Task not found: {0}")]
    TaskNotFound(UniversalUuid),
}
