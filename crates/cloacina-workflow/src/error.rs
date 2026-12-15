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

//! # Error Types
//!
//! This module defines the minimal error types that a workflow author needs.
//! These errors have no database or runtime variants. The main `cloacina` crate
//! defines those.
//!
//! ## Error Types
//!
//! - [`ContextError`]: Errors related to context operations
//! - [`TaskError`]: Errors that occur during task execution
//! - [`CheckpointError`]: Errors in task checkpointing

use chrono::{DateTime, Utc};
use thiserror::Error;

pub use cloacina_api_types::RetryHint;

/// Errors that can occur during context operations.
///
/// This minimal version only includes errors that can occur without database
/// or runtime dependencies.
#[derive(Debug, Error)]
pub enum ContextError {
    /// JSON serialization/deserialization error
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// Key not found in context
    #[error("Key not found: {0}")]
    KeyNotFound(String),

    /// Type mismatch when retrieving a value
    #[error("Type mismatch for key {0}")]
    TypeMismatch(String),

    /// Key already exists when inserting
    #[error("Key already exists: {0}")]
    KeyExists(String),

    /// Database operation failed (infrastructure error, not a key issue)
    #[error("Database error: {0}")]
    Database(String),

    /// Connection pool exhausted or unavailable
    #[error("Connection pool error: {0}")]
    ConnectionPool(String),

    /// The context has no valid execution scope (CLOACINA-T-1241)
    #[error("Invalid execution scope: {0}")]
    InvalidScope(String),
}

/// Errors that can occur during task execution.
///
/// Task errors encompass execution failures, context issues, and
/// any other problems that prevent a task from completing successfully.
#[derive(Debug, Error)]
pub enum TaskError {
    /// Task execution failed with a message
    #[error("Task execution failed: {message}")]
    ExecutionFailed {
        /// The error message of the task.
        message: String,
        /// The id of the task.
        task_id: String,
        /// When the task failed.
        timestamp: DateTime<Utc>,
    },

    /// Task execution failed, and the task says how to retry it
    /// (CLOACINA-T-1354): a provider member's [`RetryHint`]. The text is the
    /// one of [`TaskError::ExecutionFailed`], so a retry condition on the text
    /// reads the same.
    #[error("Task execution failed: {message}")]
    ExecutionFailedWithHint {
        /// The error message of the task.
        message: String,
        /// The id of the task.
        task_id: String,
        /// When the task failed.
        timestamp: DateTime<Utc>,
        /// How the task asks the executor to retry it.
        retry_hint: RetryHint,
    },

    /// Task dependency not satisfied
    #[error("Task dependency not satisfied: {dependency} required by {task_id}")]
    DependencyNotSatisfied {
        /// The id of the task that is not complete.
        dependency: String,
        /// The id of the task that needs it.
        task_id: String,
    },

    /// Task exceeded timeout
    #[error("Task timeout: {task_id} exceeded {timeout_seconds}s")]
    Timeout {
        /// The id of the task.
        task_id: String,
        /// The timeout that the task exceeded, in seconds.
        timeout_seconds: u64,
    },

    /// Context operation error within a task
    #[error("Context error in task {task_id}: {error}")]
    ContextError {
        /// The id of the task.
        task_id: String,
        /// The context error.
        error: ContextError,
    },

    /// Task validation failed
    #[error("Task validation failed: {message}")]
    ValidationFailed {
        /// What is not valid.
        message: String,
    },

    /// Unknown error
    #[error("Unknown error in task {task_id}: {message}")]
    Unknown {
        /// The id of the task.
        task_id: String,
        /// What went wrong.
        message: String,
    },

    /// Task readiness check failed
    #[error("Task readiness check failed: {task_id}")]
    ReadinessCheckFailed {
        /// The id of the task.
        task_id: String,
    },

    /// Trigger rule evaluation failed
    #[error("Trigger rule evaluation failed: {task_id}")]
    TriggerRuleFailed {
        /// The id of the task.
        task_id: String,
    },
}

/// The task id of a task error that code makes without the task id. The
/// conversion `From<ContextError> for TaskError`, which `?` uses in task code,
/// sets it. [`TaskError::with_task_id`] replaces it (CLOACINA-T-1261).
pub const UNKNOWN_TASK_ID: &str = "unknown";

impl From<ContextError> for TaskError {
    fn from(error: ContextError) -> Self {
        TaskError::ContextError {
            task_id: UNKNOWN_TASK_ID.to_string(),
            error,
        }
    }
}

impl TaskError {
    /// The retry hint of the task (CLOACINA-T-1354). `None` for each error
    /// but [`TaskError::ExecutionFailedWithHint`].
    pub fn retry_hint(&self) -> Option<RetryHint> {
        match self {
            TaskError::ExecutionFailedWithHint { retry_hint, .. } => Some(*retry_hint),
            _ => None,
        }
    }

    /// A failed execution with `message`, and with `retry_hint` when there
    /// is one: [`TaskError::ExecutionFailedWithHint`], else
    /// [`TaskError::ExecutionFailed`].
    pub fn execution_failed(
        task_id: &str,
        message: impl Into<String>,
        retry_hint: Option<RetryHint>,
    ) -> Self {
        let (message, task_id, timestamp) = (message.into(), task_id.to_string(), Utc::now());
        match retry_hint {
            Some(retry_hint) => TaskError::ExecutionFailedWithHint {
                message,
                task_id,
                timestamp,
                retry_hint,
            },
            None => TaskError::ExecutionFailed {
                message,
                task_id,
                timestamp,
            },
        }
    }

    /// This error with `task_id` in place of [`UNKNOWN_TASK_ID`]. A task id
    /// that the error already has stays. The `#[task]` macro and the executors
    /// call it when they receive the error of a task. Thus a context error that
    /// task code changes into a task error with `?` names its task
    /// (CLOACINA-T-1261).
    pub fn with_task_id(mut self, task_id: &str) -> Self {
        let id = match &mut self {
            TaskError::ExecutionFailed { task_id, .. }
            | TaskError::ExecutionFailedWithHint { task_id, .. }
            | TaskError::DependencyNotSatisfied { task_id, .. }
            | TaskError::Timeout { task_id, .. }
            | TaskError::ContextError { task_id, .. }
            | TaskError::Unknown { task_id, .. }
            | TaskError::ReadinessCheckFailed { task_id }
            | TaskError::TriggerRuleFailed { task_id } => Some(task_id),
            TaskError::ValidationFailed { .. } => None,
        };
        if let Some(id) = id
            && id == UNKNOWN_TASK_ID
        {
            *id = task_id.to_string();
        }
        self
    }
}

/// Fills the task id of a task body's error in the code the `#[task]` macro
/// generates (CLOACINA-T-1261). A body can return any error type. For a
/// [`TaskError`], the method of [`FillTaskId`] applies. For any other type, the
/// method of [`FillNoTaskId`] applies, and it does nothing. Method lookup picks
/// the first at the call `(&mut TaskIdFill(&mut error)).fill_task_id(id)`.
#[doc(hidden)]
pub struct TaskIdFill<'a, E>(pub &'a mut E);

#[doc(hidden)]
pub trait FillTaskId {
    fn fill_task_id(&mut self, task_id: &str);
}

impl FillTaskId for TaskIdFill<'_, TaskError> {
    fn fill_task_id(&mut self, task_id: &str) {
        let error = std::mem::replace(
            self.0,
            TaskError::ValidationFailed {
                message: String::new(),
            },
        );
        *self.0 = error.with_task_id(task_id);
    }
}

#[doc(hidden)]
pub trait FillNoTaskId {
    fn fill_task_id(&mut self, _task_id: &str) {}
}

impl<E> FillNoTaskId for &mut TaskIdFill<'_, E> {}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1354: a hint gives its own variant with the same text.
    #[test]
    fn an_execution_failure_keeps_its_retry_hint_and_its_text() {
        let plain = TaskError::execution_failed("t", "HTTP 500", None);
        assert!(matches!(plain, TaskError::ExecutionFailed { .. }));
        assert_eq!(plain.retry_hint(), None);

        let hinted = TaskError::execution_failed("t", "HTTP 429", Some(RetryHint::Never));
        assert_eq!(hinted.retry_hint(), Some(RetryHint::Never));
        assert_eq!(hinted.to_string(), "Task execution failed: HTTP 429");
        let TaskError::ExecutionFailedWithHint { task_id, .. } =
            TaskError::execution_failed(UNKNOWN_TASK_ID, "x", Some(RetryHint::Never))
                .with_task_id("load")
        else {
            panic!("the variant stays");
        };
        assert_eq!(task_id, "load");
    }

    #[test]
    fn with_task_id_replaces_only_the_unknown_task_id() {
        let err: TaskError = ContextError::KeyNotFound("k".into()).into();
        let TaskError::ContextError { task_id, .. } = err.with_task_id("load") else {
            panic!("a context error stays one");
        };
        assert_eq!(task_id, "load");

        let err = TaskError::Unknown {
            task_id: "other".into(),
            message: "m".into(),
        };
        let TaskError::Unknown { task_id, .. } = err.with_task_id("load") else {
            panic!("the variant stays");
        };
        assert_eq!(task_id, "other", "a task id already set stays");

        let err = TaskError::ValidationFailed {
            message: "bad".into(),
        };
        assert!(matches!(
            err.with_task_id("load"),
            TaskError::ValidationFailed { message } if message == "bad"
        ));
    }
}

/// Errors that can occur during task checkpointing.
///
/// Checkpoint errors occur when tasks attempt to save intermediate state
/// for recovery purposes.
#[derive(Debug, Error)]
pub enum CheckpointError {
    /// Failed to save checkpoint
    #[error("Failed to save checkpoint for task {task_id}: {message}")]
    SaveFailed {
        /// The id of the task.
        task_id: String,
        /// Why the save failed.
        message: String,
    },

    /// Failed to load checkpoint
    #[error("Failed to load checkpoint for task {task_id}: {message}")]
    LoadFailed {
        /// The id of the task.
        task_id: String,
        /// Why the load failed.
        message: String,
    },

    /// Checkpoint serialization error
    #[error("Checkpoint serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// Checkpoint storage error
    #[error("Checkpoint storage error: {message}")]
    StorageError {
        /// What the storage reported.
        message: String,
    },

    /// Checkpoint validation failed
    #[error("Checkpoint validation failed: {message}")]
    ValidationFailed {
        /// What is not valid.
        message: String,
    },
}
