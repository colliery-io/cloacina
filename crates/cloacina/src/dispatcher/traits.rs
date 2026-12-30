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

//! Trait definitions for dispatcher and executor abstractions.
//!
//! This module defines the core traits of the plug-in executor backends.
//! An implementor can write a custom executor (Kubernetes, serverless, message queues)
//! that works with the scheduler.

use async_trait::async_trait;
use std::sync::Arc;

use crate::dal::unified::workflow_execution::StoppedDispatch;

use super::types::{DispatchError, ExecutionResult, ExecutorMetrics, TaskReadyEvent};

/// Dispatcher hands task-ready events to the configured executor.
///
/// The dispatcher is a thin layer between the scheduler and the executors.
/// It sends every task to the one executor key that the server configures
/// (CLOACINA-T-0640). The executor selects the node or compute for a task.
///
/// # Implementation Requirements
///
/// An implementor must give:
/// - Thread safety (Send + Sync)
/// - Correct registration and lookup of executors
///
/// # Example
///
/// ```rust,ignore
/// use cloacina::dispatcher::{Dispatcher, TaskReadyEvent, TaskExecutor};
///
/// struct MyDispatcher {
///     executors: HashMap<String, Arc<dyn TaskExecutor>>,
/// }
///
/// #[async_trait]
/// impl Dispatcher for MyDispatcher {
///     async fn dispatch(&self, event: TaskReadyEvent) -> Result<(), DispatchError> {
///         let executor = self.resolve_executor(&event.task_name);
///         executor.execute(event).await?;
///         Ok(())
///     }
///     // ...
/// }
/// ```
#[async_trait]
pub trait Dispatcher: Send + Sync {
    /// Dispatch a ready task to the appropriate executor.
    ///
    /// This method sends the task to the configured executor and starts the execution.
    /// The executor implementation decides if the execution is synchronous or asynchronous.
    ///
    /// # Arguments
    ///
    /// * `event` - The task-ready event, with all the execution context
    ///
    /// # Returns
    ///
    /// * `Ok(())` - The dispatch of the task succeeded
    /// * `Err(DispatchError)` - The dispatch failed (no executor, no capacity, etc.)
    async fn dispatch(&self, event: TaskReadyEvent) -> Result<(), DispatchError>;

    /// Register an executor backend.
    ///
    /// The dispatcher keeps each executor under a string key.
    /// The dispatcher sends each task to the executor under its configured key.
    ///
    /// # Arguments
    ///
    /// * `key` - Unique identifier for this executor
    /// * `executor` - The executor implementation
    fn register_executor(&self, key: &str, executor: Arc<dyn TaskExecutor>);

    /// Check if the dispatcher has any executor with available capacity.
    ///
    /// The scheduler can use this to slow down task marking when
    /// all executors are at capacity.
    fn has_capacity(&self) -> bool;

    /// Get the executor key that would handle a given task.
    ///
    /// Use it to debug and monitor which executor will handle a task.
    fn resolve_executor_key(&self, task_name: &str) -> String;

    /// Returns `true` if the dispatcher has an executor under `key`.
    ///
    /// The startup code uses it to check the configured `default_executor` key.
    /// A typo then fails at once. Without the check, all work goes quietly
    /// to an executor that does not exist (CLOACINA-T-0640).
    fn has_executor(&self, key: &str) -> bool;

    /// Gives the dispatches that a cancel of their runs ended to the executor
    /// ([`TaskExecutor::stop_dispatches`]). The default implementation does
    /// nothing.
    async fn stop_dispatches(&self, _stopped: &[StoppedDispatch], _reason: &str) {}
}

/// Executor receives task-ready events and executes them.
///
/// This trait is a backend that executes tasks. An implementation can be a
/// local thread pool, or remote execution on Kubernetes, serverless
/// platforms, or message queues.
///
/// # Implementation Requirements
///
/// An implementor must give:
/// - Thread safety (Send + Sync)
/// - Correct management of resources (concurrency limits)
/// - Accurate reports of capacity
/// - Clean isolation of each execution
///
/// # Example
///
/// ```rust,ignore
/// use cloacina::dispatcher::{TaskExecutor, TaskReadyEvent, ExecutionResult};
///
/// struct KubernetesExecutor {
///     client: kube::Client,
///     namespace: String,
/// }
///
/// #[async_trait]
/// impl TaskExecutor for KubernetesExecutor {
///     async fn execute(&self, event: TaskReadyEvent) -> Result<ExecutionResult, DispatchError> {
///         // Create a Kubernetes Job for the task
///         let job = self.create_job(&event).await?;
///         let result = self.wait_for_completion(job).await?;
///         Ok(result)
///     }
///     // ...
/// }
/// ```
#[async_trait]
pub trait TaskExecutor: Send + Sync {
    /// Execute a task from a ready event.
    ///
    /// The executor must:
    /// - run the task as its paradigm requires
    /// - manage the execution timeouts
    /// - capture the output context
    /// - report the completion status
    ///
    /// # Arguments
    ///
    /// * `event` - The task-ready event, with the execution context
    ///
    /// # Returns
    ///
    /// * `Ok(ExecutionResult)` - The task completed (the result holds success or failure)
    /// * `Err(DispatchError)` - The execution infrastructure failed
    async fn execute(&self, event: TaskReadyEvent) -> Result<ExecutionResult, DispatchError>;

    /// Check if this executor can accept more work.
    ///
    /// The dispatcher sends work only to an executor with available capacity.
    fn has_capacity(&self) -> bool;

    /// Get executor metrics for monitoring.
    ///
    /// Returns current statistics about the executor's state and performance.
    fn metrics(&self) -> ExecutorMetrics;

    /// Get a human-readable name for this executor type.
    ///
    /// Logs and debug output use it.
    fn name(&self) -> &str;

    /// Stops the work of dispatches that a cancel of their runs ended
    /// (CLOACINA-T-1748). The database has the end of their tasks already.
    ///
    /// An executor that sends its tasks to other processes tells them here.
    /// The default implementation does nothing: an executor that renews its
    /// claim on the task row sees there that the task ended.
    async fn stop_dispatches(&self, _stopped: &[StoppedDispatch], _reason: &str) {}
}
