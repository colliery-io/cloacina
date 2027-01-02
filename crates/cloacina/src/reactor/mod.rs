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

//! # Reactor
//!
//! The reactor runtime and its machinery. A reactor takes the boundaries of
//! its accumulators and fires the computation graphs and the workflows that
//! subscribe to it.
//!
//! - [`runtime`]: [`ReactorRuntime`], which runs one reactor, and its
//!   [`ReactorHandle`].
//! - [`endpoints`]: the endpoints of accumulators and reactors, by tenant.
//! - [`host`]: reactors that run outside this process.
//! - [`ownership`], [`lock_key`] and [`routing`]: the replica that owns a
//!   reactor, and how events get to it.
//! - [`start_hold`]: the wait for the graphs of other packages before the
//!   first fire.
//! - [`state_store`] and [`limits`]: where a reactor keeps its state, and its
//!   size limits.
//! - [`metrics_relay`] and [`report`]: the metrics and the reports of a
//!   reactor that runs on an agent.
//!
//! The accumulators are in [`crate::accumulator`]. The `Reactor` trait that
//! the `#[reactor]` macro implements is [`crate::Reactor`].

pub mod endpoints;
pub(crate) mod firing_payload;
pub mod host;
pub mod limits;
pub mod lock_key;
pub mod metrics_relay;
pub mod ownership;
pub mod report;
pub mod routing;
pub mod runtime;
pub mod start_hold;
pub mod state_store;

pub use runtime::{
    CompiledGraphFn, InputStrategy, ManualCommand, ReactionMode, ReactorFireDecider, ReactorHandle,
    ReactorHealth, ReactorRuntime,
};
