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

//! # Cloacina Workflow - Minimal Types for Workflow Authoring
//!
//! This crate gives the minimal set of types that a Cloacina workflow needs to
//! compile. It does not bring in heavy runtime dependencies, such as database drivers.
//!
//! ## Purpose
//!
//! A workflow author who only compiles workflows can depend on this small crate
//! instead of the full `cloacina` crate. This gives:
//!
//! - Faster compile times
//! - Smaller binary sizes
//! - Easier cross-compilation (no native database drivers)
//! - A clear line between the code that defines a workflow and the code that runs it
//!
//! ## Types Provided
//!
//! - [`Context`] - Data container for sharing values between tasks
//! - [`Task`] - Trait defining executable tasks
//! - [`TaskState`] - Task execution state enum
//! - [`TaskNamespace`] - Hierarchical task identification
//! - [`TaskError`], [`ContextError`], [`CheckpointError`] - Error types
//! - [`RetryPolicy`], [`BackoffStrategy`], [`RetryCondition`] - Retry configuration
//!
//! ## Usage
//!
//! ```rust
//! use cloacina_workflow::{Context, TaskError};
//!
//! // Create a context
//! let mut ctx = Context::<serde_json::Value>::new();
//! ctx.insert("key", serde_json::json!("value")).unwrap();
//!
//! // Access data
//! let value = ctx.get("key").unwrap();
//! ```
//!
//! ## With the Task Macro
//!
//! The default `macros` feature includes the macros, so one import is sufficient:
//!
//! ```rust,ignore
//! use cloacina_workflow::{task, Context, TaskError};
//!
//! #[task(id = "my_task", dependencies = [])]
//! async fn my_task(ctx: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
//!     ctx.insert("result", serde_json::json!("done"))?;
//!     Ok(())
//! }
//! ```

#![warn(missing_docs)]

pub mod context;
pub mod cron_evaluator;
pub mod error;
pub mod input_interface;
pub mod namespace;
pub mod retry;
pub mod secret;
pub mod task;
pub mod trigger;

// Re-export primary types at crate root for convenience
pub use context::{Context, TASK_ATTEMPT_KEY};
pub use error::RetryHint;
pub use error::{CheckpointError, ContextError, TaskError, UNKNOWN_TASK_ID};
pub use input_interface::{InputSlot, schema_for};
pub use namespace::{TaskNamespace, parse_namespace};
pub use retry::{BackoffStrategy, RetryCondition, RetryPolicy, RetryPolicyBuilder};
pub use secret::{SecretAccessError, SecretResolver, SecretResolverError};
pub use task::{Task, TaskState};
// CLOACINA-T-1027: what a task declares for its placement on a fleet.
pub use cloacina_api_types::TaskPlacement;
/// The priority scale and its rules (CLOACINA-T-1045).
pub use cloacina_api_types::priority;
pub use trigger::{Trigger, TriggerError, TriggerResult};

// Re-export macros when the feature is enabled
#[cfg(feature = "macros")]
pub use cloacina_macros::{task, trigger, workflow};

/// Private re-exports used by generated macro code. Not part of the public API.
#[doc(hidden)]
pub mod __private {
    // CLOACINA-T-0737: generated PACKAGED-branch code routes its runtime
    // companions through here, so package authors stop hand-adding deps the
    // macros (not their code) need. async-trait/chrono are unconditional
    // deps of this crate; tokio stays behind the macros feature.
    pub use async_trait;
    pub use chrono;
    // CLOACINA-T-1308: the cursor of a `#[trigger]` function is JSON.
    pub use serde_json;
    // CLOACINA-T-1261: the `#[task]` macro fills the task id of a body's
    // `TaskError` through these.
    pub use crate::error::{FillNoTaskId, FillTaskId, TaskIdFill};
    #[cfg(feature = "macros")]
    pub use tokio;
}
