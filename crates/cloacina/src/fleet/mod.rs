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

//! The fleet packets that use engine types (COLLIERY-I-0113).
//!
//! The poll packets use `Context` and the trigger types. The reactor packets
//! use `ReactorLimits` and the package metadata. `cloacina-server` (the
//! `FleetExecutor` and the agent endpoints) and the `cloacina-agent` binary
//! (CLOACINA-T-0632) share them. The other wire types of the protocol are in
//! the `cloacina-fleet-protocol` crate (CLOACINA-T-1448).
//!
//! The poll and reactor packets, and the re-exports from `cloacina-api-types`
//! that only the agent uses, build only with the feature `server-internal`
//! (CLOACINA-T-1449).

#[cfg(feature = "server-internal")]
pub mod poll;
#[cfg(feature = "server-internal")]
pub mod reactor;

#[cfg(feature = "server-internal")]
pub use poll::{
    POLL_JOB_CAPABILITY, POLL_PACKET_KIND, PollFailure, PollWorkPacket, poll_answer_from_outcome,
    poll_outcome, poll_outcome_with_cursor, poll_result_from_outcome,
};
#[cfg(feature = "server-internal")]
pub use reactor::{
    REACTOR_COMMAND_KIND_PREFIX, REACTOR_EVENT_KIND_PREFIX, REACTOR_JOB_CAPABILITY,
    REACTOR_PACKET_KIND, ReactorEventPacket, ReactorPackagePart, ReactorStartPacket,
    reactor_command_kind, reactor_event_kind, reactor_hold_recipient, reactor_stop_id,
};

/// The plugin interface version of the packaged Rust workflows that this build
/// loads: the `version` of `#[fidius::plugin_interface]` on `CloacinaPlugin`
/// (CLOACINA-T-1086). A compiler records it on each Rust package that it
/// builds. An agent reports it at registration. The server dispatches a package
/// only to an agent with the same number.
pub const PLUGIN_INTERFACE_VERSION: u32 =
    cloacina_workflow_plugin::__fidius_CloacinaPlugin::CloacinaPlugin_INTERFACE_VERSION;

// CLOACINA-T-1086: the release rules between a server and its agents.
#[cfg(feature = "server-internal")]
pub use cloacina_api_types::version;

// CLOACINA-T-1027: the quantity parsers an agent reads its `--cpu` and
// `--memory` totals with, and a task's placement.
#[cfg(feature = "server-internal")]
pub use cloacina_api_types::resources::{TaskPlacement, parse_cpu_millis, parse_memory_bytes};

// CLOACINA-T-1028: the default of the agent's own share of its memory.
#[cfg(feature = "server-internal")]
pub use cloacina_api_types::fleet::{
    DEFAULT_AGENT_RESERVED_MEMORY, DEFAULT_AGENT_RESERVED_MEMORY_BYTES,
};
