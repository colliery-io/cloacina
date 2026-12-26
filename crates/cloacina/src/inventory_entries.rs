/*
 *  Copyright 2026 Colliery Software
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

//! Inventory entry types that seed the registries at link time.
//!
//! The macros (`#[task]`, `#[workflow]`, `#[trigger]`, `#[computation_graph]`,
//! and the stream-backend registration helper) emit
//! `inventory::submit!` statements of these types instead of `#[ctor]`
//! constructors. The runtime reads them after `main()` starts, with `inventory::iter`.
//! This removes the bug in the order of initialization that sank COLLIERY-I-0094.
//!
//! The entries hold function pointers, not `Box<dyn Fn>`, because `inventory` stores
//! entries in a linker section with `'static` + `Sized` bounds. A closure with no
//! captures at the macro call site becomes a `fn` pointer automatically, so
//! the macro code stays the same.
//!
//! This file only declares the types. `Runtime` in `runtime.rs` reads the
//! entries with `inventory::iter`.

use crate::accumulator::stream_backend::{StreamBackendFuture, StreamConfig};
use crate::workflow::Workflow;

// COLLIERY-I-0101 + CLOACINA-T-0552: inventory entries reachable from packaged cdylibs all
// live in `cloacina-workflow-plugin` (a leaf crate). Re-exported here so
// existing engine paths (`crate::ReactorEntry`, `cloacina::TaskEntry`, …)
// keep resolving.
pub use cloacina_workflow_plugin::{
    ComputationGraphEntry, ReactorEntry, TaskEntry, TriggerEntry, TriggerlessGraphEntry,
};

/// Workflow entry emitted by `#[workflow]`. Stays in cloacina because
/// `Workflow` is an engine-only runtime type.
pub struct WorkflowEntry {
    /// The name of the workflow.
    pub name: &'static str,
    /// The function that builds the workflow.
    pub constructor: fn() -> Workflow,
}
inventory::collect!(WorkflowEntry);

/// Stream-backend entry emitted by the stream-backend registration helper.
///
/// The factory is a function pointer. It takes an owned `StreamConfig` and
/// returns a future on the heap. At seed time the runtime wraps the
/// pointer into a `Box<dyn Fn(StreamConfig) -> Pin<Box<Future<..>>> + Send + Sync>`.
/// This gives it the same shape as a backend that registers at run time.
pub type StreamBackendFactoryFn = fn(StreamConfig) -> StreamBackendFuture;

/// An inventory entry for one stream backend: its type name and its factory.
pub struct StreamBackendEntry {
    /// The backend type name that the entry registers.
    pub type_name: &'static str,
    /// The function that makes the backend.
    pub factory: StreamBackendFactoryFn,
}
inventory::collect!(StreamBackendEntry);
