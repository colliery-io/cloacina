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

//! The fleet protocol between the server and its agents (COLLIERY-I-0113).
//!
//! These are protocol types with no diesel. They use only a few engine types:
//! `Context`, `RetryHint` and `ReactorLimits`. `cloacina-server` (the
//! `FleetExecutor` and the agent endpoints) and the `cloacina-agent` binary
//! (CLOACINA-T-0632) share them, and a later SDK can use them too. OQ-E (a shared crate
//! with the [[COLLIERY-I-0112]] SDK) can move them with no change in behavior.

pub mod poll;
pub mod protocol;
pub mod reactor;

pub use poll::{
    POLL_JOB_CAPABILITY, POLL_PACKET_KIND, PollFailure, PollWorkPacket, poll_answer_from_outcome,
    poll_outcome, poll_outcome_with_cursor, poll_result_from_outcome,
};
pub use protocol::*;
pub use reactor::{
    REACTOR_COMMAND_KIND_PREFIX, REACTOR_EVENT_KIND_PREFIX, REACTOR_JOB_CAPABILITY,
    REACTOR_PACKET_KIND, ReactorEventPacket, ReactorPackagePart, ReactorStartPacket,
    reactor_command_kind, reactor_event_kind, reactor_hold_recipient, reactor_stop_id,
};

// CLOACINA-T-1086: the release rules between a server and its agents.
pub use cloacina_api_types::version;

// CLOACINA-T-1027: the quantity parsers an agent reads its `--cpu` and
// `--memory` totals with, and a task's placement.
pub use cloacina_api_types::resources::{TaskPlacement, parse_cpu_millis, parse_memory_bytes};

// CLOACINA-T-1028: the default of the agent's own share of its memory.
pub use cloacina_api_types::fleet::{
    DEFAULT_AGENT_RESERVED_MEMORY, DEFAULT_AGENT_RESERVED_MEMORY_BYTES,
};
