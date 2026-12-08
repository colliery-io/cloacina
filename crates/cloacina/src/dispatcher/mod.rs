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

//! # Dispatcher Layer for Executor Decoupling
//!
//! The dispatcher module puts a simple interface between the scheduler and the executor.
//! With it, you can plug in a different executor backend.
//! The scheduler and the executor do not have to poll the database to work together.
//!
//! ## Architecture
//!
//! ```text
//! Scheduler (mark_ready) --> Dispatcher --> Executor
//! ```
//!
//! The dispatcher receives `TaskReadyEvent`s from the scheduler. It sends every
//! task to the one executor that the server configures (CLOACINA-T-0640). The executor
//! selects the node or compute for a task. The scheduler and the dispatcher do not.
//!
//! ## Key Components
//!
//! - [`TaskReadyEvent`]: the event that the scheduler sends when a task becomes ready to execute
//! - [`Dispatcher`]: the trait that dispatches events to the configured executor
//! - [`TaskExecutor`]: the trait of executor backends that receive and execute tasks
//! - [`DefaultDispatcher`]: the standard implementation, with one executor
//!
//! ## Usage
//!
//! ```rust,ignore
//! use cloacina::dispatcher::{DefaultDispatcher, TaskReadyEvent};
//! use cloacina::dispatcher::TaskExecutor;
//!
//! // Dispatch every task to the "default" (thread) executor.
//! let mut dispatcher = DefaultDispatcher::new(dal, "default");
//!
//! // Register executor backends
//! dispatcher.register_executor("default", Arc::new(thread_executor));
//!
//! // Dispatch ready tasks
//! dispatcher.dispatch(event).await?;
//! ```

pub mod default;
pub mod traits;
pub mod types;

pub use default::DefaultDispatcher;
pub use traits::{Dispatcher, TaskExecutor};
pub use types::{
    Admission, DispatchError, ExecutionResult, ExecutionStatus, ExecutorMetrics, TaskReadyEvent,
};
