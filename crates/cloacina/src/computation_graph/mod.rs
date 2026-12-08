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
//! The runtime of computation graphs: accumulators, reactors, the scheduler
//! that runs them, and the types between the code of the
//! `#[computation_graph]` macro and the reactor.
//!
//! - [`accumulator`]: the accumulator traits and their runtimes.
//! - [`reactor`]: the reactor, which fires a graph from its accumulators.
//! - [`scheduler`]: loads, supervises and stops reactors and graphs.
//! - [`registry`]: the endpoints of accumulators and reactors, by tenant.
//! - [`state_store`] and [`limits`]: where a reactor keeps its state, and its
//!   size limits.
//! - [`InputCache`]: the last boundary of each source, which the reactor
//!   holds.
//! - [`GraphResult`]: what the compiled graph function gives.
//! - [`SourceName`]: the name of an accumulator source.

pub mod accumulator;
pub mod embedded;
pub mod global_registry;
pub mod limits;
pub mod metrics_relay;
pub mod packaging_bridge;
pub mod reactor;
pub mod reactor_host;
pub mod reactor_lock_key;
pub mod reactor_ownership;
pub mod reactor_routing;
pub mod registry;
pub mod report;
pub mod scheduler;
pub mod state_store;
pub mod stream_backend;
pub mod triggerless;
pub mod types;

pub use accumulator::{
    Accumulator, AccumulatorContext, AccumulatorError, AccumulatorRuntimeConfig, BatchAccumulator,
    BatchAccumulatorConfig, BoundarySender, EventSource, PollingAccumulator, accumulator_runtime,
    accumulator_runtime_with_source, batch_accumulator_runtime, flush_signal,
    polling_accumulator_runtime, shutdown_signal,
};
pub use global_registry::ComputationGraphRegistration;
pub use triggerless::{TriggerlessGraph, TriggerlessGraphFn, TriggerlessGraphRegistration};
pub use types::{GraphError, GraphResult, InputCache, SourceName};
