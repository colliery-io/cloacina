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

//! # Task Trait and State
//!
//! This module gives the core `Task` trait and the `TaskState` enum. They define
//! the executable tasks of Cloacina workflows.

use crate::context::Context;
use crate::error::{CheckpointError, TaskError};
use crate::namespace::TaskNamespace;
use crate::retry::RetryPolicy;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The execution state of a task through its lifecycle.
///
/// A task moves through these states during an execution. The states show the
/// current status, and they make error handling and recovery possible.
///
/// # State Transitions
///
/// - `Pending` -> `Running`: When task execution begins
/// - `Running` -> `Completed`: When task completes successfully
/// - `Running` -> `Failed`: When task encounters an error
/// - `Failed` -> `Running`: When the task retries
/// - `Pending` or `Running` -> `Cancelled`: When a cancel stops the execution
///
/// Terminal states (`Completed` and `Failed`) do not change to other states,
/// except for a retry. `Cancelled` is terminal: nothing moves a cancelled task,
/// not a retry and not a late result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum TaskState {
    /// The task is in the registry but has not started
    Pending,
    /// Task is currently executing
    Running {
        /// When the task started.
        start_time: DateTime<Utc>,
    },
    /// Task finished successfully
    Completed {
        /// When the task completed.
        completion_time: DateTime<Utc>,
    },
    /// Task encountered an error
    Failed {
        /// The error message.
        error: String,
        /// When the task failed.
        failure_time: DateTime<Utc>,
    },
    /// The executor skipped the task (e.g., its trigger rule does not match)
    Skipped {
        /// Why the executor skipped the task.
        reason: String,
        /// When the executor skipped the task.
        skip_time: DateTime<Utc>,
    },
    /// A cancel stopped the execution before the task ended. A terminal
    /// state, like `Completed` and `Failed`: nothing moves a cancelled task.
    Cancelled {
        /// When the cancel stopped the task.
        cancel_time: DateTime<Utc>,
    },
}

impl TaskState {
    /// Returns true if the task is in the completed state
    pub fn is_completed(&self) -> bool {
        matches!(self, TaskState::Completed { .. })
    }

    /// Returns true if the task is in the failed state
    pub fn is_failed(&self) -> bool {
        matches!(self, TaskState::Failed { .. })
    }

    /// Returns true if the task is currently running
    pub fn is_running(&self) -> bool {
        matches!(self, TaskState::Running { .. })
    }

    /// Returns true if the task is pending execution
    pub fn is_pending(&self) -> bool {
        matches!(self, TaskState::Pending)
    }

    /// Returns true if the task is in the skipped state
    pub fn is_skipped(&self) -> bool {
        matches!(self, TaskState::Skipped { .. })
    }

    /// Returns true if the task stopped because a cancel stopped its execution
    pub fn is_cancelled(&self) -> bool {
        matches!(self, TaskState::Cancelled { .. })
    }
}

/// Core trait that defines an executable task in a workflow.
///
/// Tasks are the fundamental units of work in Cloacina. Most users use the
/// `#[task]` macro and do not implement this trait directly. The macro gives
/// automatic registration, code fingerprints, and a convenient syntax.
///
/// # Task Execution Model
///
/// Tasks follow a simple but powerful execution model:
///
/// 1. **Input**: Receive a context containing data from previous tasks
/// 2. **Processing**: Execute the task's business logic
/// 3. **Output**: Update the context with results
/// 4. **Completion**: Return success or failure
///
/// # Using the Macro (Recommended)
///
/// ```rust,ignore
/// use cloacina_workflow::*;
///
/// #[task(id = "my_task", dependencies = [])]
/// async fn my_task(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
///     // Your task logic here
///     Ok(())
/// }
/// ```
#[async_trait]
pub trait Task: Send + Sync {
    /// Executes the task with the provided context.
    ///
    /// This is the main entry point for task execution. The method receives
    /// a context containing data from previous tasks and should return an
    /// updated context with any new or modified data.
    ///
    /// # Arguments
    ///
    /// * `context` - The execution context containing task data
    ///
    /// # Returns
    ///
    /// * `Ok(Context)` - Updated context with task results
    /// * `Err(TaskError)` - If the task execution fails
    async fn execute(
        &self,
        context: Context<serde_json::Value>,
    ) -> Result<Context<serde_json::Value>, TaskError>;

    /// Returns the unique identifier for this task.
    ///
    /// The task ID must be unique within a Workflow or TaskRegistry.
    /// It's used for dependency resolution and task lookup.
    fn id(&self) -> &str;

    /// Returns the list of task namespaces that this task depends on.
    ///
    /// Dependencies define the execution order - this task will only
    /// execute after all its dependencies have completed successfully.
    fn dependencies(&self) -> &[TaskNamespace];

    /// Returns the IDs of the dependencies that the source of the task declares
    /// (CLOACINA-T-1607).
    ///
    /// The struct that `#[task]` makes gives the list of its `dependencies`
    /// attribute here. Its [`Self::dependencies`] stays empty until a workflow
    /// sets it. A test runner uses this list for a task with no workflow. The
    /// scheduler does not use it. The default is an empty list.
    fn declared_dependencies(&self) -> &[&str] {
        &[]
    }

    /// Saves a checkpoint for this task.
    ///
    /// A task calls this method to save intermediate state during its execution.
    /// The default implementation is a no-op. A task can override it with its
    /// own checkpoint logic.
    ///
    /// # Arguments
    ///
    /// * `context` - The current execution context
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If checkpointing succeeds
    /// * `Err(CheckpointError)` - If checkpointing fails
    ///
    /// # Errors
    ///
    /// Returns a [`CheckpointError`] when the task cannot save its checkpoint.
    /// The default implementation returns no error.
    fn checkpoint(&self, _context: &Context<serde_json::Value>) -> Result<(), CheckpointError> {
        // Default implementation - tasks can override for custom checkpointing
        Ok(())
    }

    /// Returns the retry policy for this task.
    ///
    /// This method defines what the task does when it fails. The policy holds the
    /// number of retry attempts, the backoff strategy, and the conditions for a retry.
    ///
    /// The default implementation returns a sensible production-ready policy
    /// with exponential backoff and 3 retry attempts.
    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy::default()
    }

    /// Returns the trigger rules for this task.
    ///
    /// Trigger rules define the conditions for this task to execute, in addition
    /// to its dependencies. The default implementation returns an "Always" trigger
    /// rule. With it, the task executes when all its dependencies are complete.
    ///
    /// # Returns
    ///
    /// A JSON value representing the trigger rules for this task.
    fn trigger_rules(&self) -> serde_json::Value {
        serde_json::json!({"type": "Always"})
    }

    /// Returns a code fingerprint for content-based versioning.
    ///
    /// This method returns a hash of the implementation code of the task. With
    /// the hash, Workflow versioning finds changes automatically.
    ///
    /// The default implementation returns None: the task has no code fingerprint.
    /// The tasks that the `#[task]` macro generates give fingerprints automatically.
    ///
    /// # Returns
    ///
    /// - `Some(String)` - A hex-encoded hash of the task's code content
    /// - `None` - The task has no code fingerprint
    fn code_fingerprint(&self) -> Option<String> {
        None
    }

    /// Returns whether this task requires a `TaskHandle` for execution control.
    ///
    /// The `#[task]` macro finds tasks that accept a `TaskHandle` parameter. These
    /// tasks return `true`. Then the executor gives a handle through task-local
    /// storage before it calls `execute()`.
    ///
    /// The default implementation returns `false`.
    fn requires_handle(&self) -> bool {
        false
    }

    /// Returns this task's own time limit, when it has one.
    ///
    /// `None` (the default) means the task has no limit of its own and the
    /// executor's configured limit applies. `Some(limit)` replaces the
    /// executor's limit for this task. `#[task(timeout_seconds = N)]` sets it.
    ///
    /// On an agent fleet, the server caps the limit at its configured maximum.
    fn timeout(&self) -> Option<std::time::Duration> {
        None
    }

    /// Returns where the task wants to run on an agent fleet, and what it asks for
    /// (CLOACINA-T-1027). This is its agent pool, its CPU and memory requests,
    /// and the `inline` mark.
    ///
    /// The default declares nothing: the pool `default`, no request, not
    /// inline. `#[task(pool = "large", cpu = "4", memory = "32Gi")]` sets it.
    ///
    /// The fleet places the task on an agent of its pool that has room for
    /// the requests. Only placement uses a request. The in-process
    /// executor does not read it.
    fn placement(&self) -> crate::TaskPlacement {
        crate::TaskPlacement::default()
    }
}
