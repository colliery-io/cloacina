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

//! A reactor that runs on an agent (CLOACINA-A-0024, COLLIERY-I-0689).
//!
//! On a server with the graph runner, a reactor, its accumulators and the
//! graphs bound to it run in one long-lived worker process on an agent of the
//! tenant. The server assigns each reactor to one agent, with an epoch, and
//! sends a [`ReactorStartPacket`] on the delivery outbox. The agent keeps the
//! push of the start in work for as long as the reactor runs, so its
//! heartbeat renews the lease of the outbox row (CLOACINA-A-0016), and acks
//! it when the reactor stops.
//!
//! A stop is a [`CancelPacket`](super::protocol::CancelPacket) whose
//! `dispatch_id` is [`reactor_stop_id`].
//!
//! An agent that can run reactors registers [`REACTOR_JOB_CAPABILITY`]. The
//! server assigns reactors only to such an agent, so an agent of a release
//! before this one is never sent a start.

use serde::{Deserialize, Serialize};

use super::protocol::ArtifactRef;
use cloacina_workflow_plugin::types::AccumulatorConfig;
use cloacina_workflow_plugin::{GraphPackageMetadata, ReactorPackageMetadata};

/// Substrate push `kind` of a [`ReactorStartPacket`].
pub const REACTOR_PACKET_KIND: &str = "agent_reactor";

/// The capability an agent registers when it can run reactors.
pub const REACTOR_JOB_CAPABILITY: &str = "job:reactor";

/// Start one reactor on the agent, as its owner at `epoch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactorStartPacket {
    pub protocol_version: u32,
    /// Tenant scope (same meaning as `WorkPacket::tenant_id`).
    pub tenant_id: Option<String>,
    pub reactor_name: String,
    /// The owner's epoch. The server refuses a checkpoint of an older epoch.
    /// The agent ignores a start whose epoch is not above the one it runs.
    pub epoch: i64,
    /// The packages that take part: the one that declares the reactor, and
    /// each one with a graph bound to it.
    pub packages: Vec<ReactorPackagePart>,
    /// The memory limit of the worker. Absent: the agent's default share.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
}

/// What one package gives to a reactor. The agent has only the package's
/// library, so the server sends the parts of the stored package document and
/// of the manifest that the load needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactorPackagePart {
    pub package_name: String,
    /// The package's build.
    pub artifact: ArtifactRef,
    /// `"rust"` (or absent) or `"python"`, as in `WorkPacket::language`.
    #[serde(default)]
    pub language: Option<String>,
    /// The declaration of the reactor, when this package declares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactor: Option<ReactorPackageMetadata>,
    /// The package's graph, when it is bound to the reactor. The manifest's
    /// accumulator settings and input strategy are already applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<GraphPackageMetadata>,
    /// The manifest's accumulator settings, for the reactor's declaration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accumulator_overrides: Vec<AccumulatorConfig>,
}

/// `POST /v1/agent/reactor/checkpoint`: the owner's checkpoint of a reactor
/// (CLOACINA-T-1319). The server stores it only when the agent is the owner
/// at `epoch`; else it answers 409 [`REACTOR_EPOCH_STALE`], and the agent
/// stops the reactor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactorCheckpointRequest {
    pub protocol_version: u32,
    pub agent_id: String,
    pub reactor_name: String,
    pub epoch: i64,
    /// The owner's count of this checkpoint: it rises with each write of the
    /// reactor's state.
    pub version: u64,
    /// The base64 of all the state of the reactor and its accumulators.
    pub state: String,
    /// The firings since the checkpoint before: the server writes each for
    /// the tenant's subscribed workflows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub firings: Vec<crate::computation_graph::state_store::FiringRecord>,
}

/// The answer to a stored checkpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactorCheckpointResponse {
    pub protocol_version: u32,
    /// The version that is stored now.
    pub stored_version: u64,
}

/// The answer to `GET /v1/agent/reactor/checkpoint`: where the owner starts
/// the reactor from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactorCheckpointRead {
    pub protocol_version: u32,
    /// The base64 of the last stored checkpoint. Absent: none is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// The error code of a checkpoint call by an agent that is not the owner of
/// the reactor at the epoch it names.
pub const REACTOR_EPOCH_STALE: &str = "reactor_epoch_stale";

impl ReactorStartPacket {
    /// The id a stop of this start names.
    pub fn stop_id(&self) -> String {
        reactor_stop_id(self.tenant_id.as_deref(), &self.reactor_name, self.epoch)
    }
}

/// The `dispatch_id` of the cancel packet that stops a reactor at `epoch`.
pub fn reactor_stop_id(tenant: Option<&str>, reactor: &str, epoch: i64) -> String {
    format!("reactor:{}:{}:{}", tenant.unwrap_or(""), reactor, epoch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_packet_round_trips_and_names_its_stop() {
        let packet = ReactorStartPacket {
            protocol_version: 1,
            tenant_id: Some("acme".into()),
            reactor_name: "rx".into(),
            epoch: 3,
            packages: vec![ReactorPackagePart {
                package_name: "pkg".into(),
                artifact: ArtifactRef {
                    digest: "abc".into(),
                    fetch_url: "/v1/agent/artifact/abc".into(),
                    build_target_triple: "x86_64-linux".into(),
                },
                language: None,
                reactor: None,
                graph: None,
                accumulator_overrides: Vec::new(),
            }],
            memory_bytes: None,
        };
        let json = serde_json::to_string(&packet).unwrap();
        let back: ReactorStartPacket = serde_json::from_str(&json).unwrap();
        assert_eq!(back.stop_id(), "reactor:acme:rx:3");
        assert_eq!(back.packages[0].artifact.digest, "abc");
        assert_eq!(reactor_stop_id(None, "rx", 1), "reactor::rx:1");
    }
}
