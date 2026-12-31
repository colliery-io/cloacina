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

//! # Task Executor
//!
//! The task executor runs tasks through the dispatcher.
//! The scheduler pushes an event to an executor when a task is ready. The executor
//! then runs the task, loads its context and keeps its state.
//!
//! ## Key Features
//!
//! - **Push-based execution**: the scheduler dispatches tasks directly to executors.
//! - **Atomic task claims**: a database lock lets only one executor claim a task.
//! - **Context load on demand**: the executor loads dependency contexts when the task runs.
//! - **Merge of dependency contexts**: for a key conflict, the value of the task that has
//!   seen the other value wins. With no such task, the dependency listed last wins.
//! - **Concurrency control**: a semaphore enforces a configurable limit.
//! - **Time limits**: each task has a time limit, and a task that passes it stops.
//!
//! ## Components
//!
//! - `ThreadTaskExecutor`: the default executor, which implements the `TaskExecutor` trait
//! - `WorkflowExecutor`: the trait for workflow executions, their results and their status
//!
//! ## Configuration
//!
//! `ExecutorConfig` configures the executor:
//! - Concurrency limits (`max_concurrent_tasks`)
//! - Time limits (`task_timeout`)
//!
//! ## Thread Safety
//!
//! All components are safe across threads, and you can use them concurrently.

pub mod context_builder;
mod context_merge;
/// Size limits on a task context (CLOACINA-T-1047).
pub mod context_size;
/// Slot access for packaged tasks that defer (CLOACINA-T-0897).
pub(crate) mod deferral_registry;
/// The engine's `CloacinaHost` implementation. It serves the `defer_until`
/// callbacks of packaged tasks (CLOACINA-T-0897).
pub mod host_impl;
pub mod result_handler;
pub mod slot_token;
pub mod task_handle;
pub mod thread_task_executor;
pub mod types;
pub mod workflow_executor;

pub use context_builder::TaskContextBuilder;
pub use context_merge::TaskInput;
pub use context_size::{ContextKind, ContextSizeLimits};
pub use result_handler::TaskResultHandler;

pub use host_impl::EngineHost;
pub use slot_token::SlotToken;
pub use task_handle::{
    TaskHandle, current_task_execution_id, return_task_handle, take_task_handle,
    with_task_execution_id, with_task_handle,
};
pub use thread_task_executor::ThreadTaskExecutor;
pub use types::{ClaimedTask, ExecutorConfig};
pub use workflow_executor::{
    StatusCallback, TaskResult, WorkflowExecution, WorkflowExecutionError, WorkflowExecutionResult,
    WorkflowExecutor, WorkflowStatus,
};
