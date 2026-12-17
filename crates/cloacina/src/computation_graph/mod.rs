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

//! # Computation Graph Runtime
//!
//! The parts of a computation graph that are not its reactor: the scheduler
//! that runs graphs, the types between the code of the `#[computation_graph]`
//! macro and the reactor, trigger-less graphs and graphs in a workflow.
//!
//! - [`scheduler`]: loads, supervises and stops reactors and graphs.
//! - [`triggerless`]: graphs that run only inside a workflow task.
//! - [`embedded`]: graphs in a workflow.
//! - [`InputCache`]: the last boundary of each source, which the reactor
//!   holds.
//! - [`GraphResult`]: what the compiled graph function gives.
//! - [`SourceName`]: the name of an accumulator source.
//!
//! The reactor is in [`crate::reactor`], and the accumulators are in
//! [`crate::accumulator`].

pub mod embedded;
pub mod global_registry;
pub mod packaging_bridge;
pub mod scheduler;
pub mod triggerless;
pub mod types;

pub use global_registry::ComputationGraphRegistration;
pub use triggerless::{TriggerlessGraph, TriggerlessGraphFn, TriggerlessGraphRegistration};
pub use types::{GraphError, GraphResult, InputCache, SourceName};
