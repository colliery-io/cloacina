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
//! On a server with the graph runner, a reactor runs on an agent of the
//! tenant. The reactor, its accumulators and the graphs bound to it run in one
//! long-lived worker process. The server assigns each reactor to one agent,
//! with an epoch, and sends a [`ReactorStartPacket`] on the delivery outbox.
//! The agent keeps the push of the start in work while the reactor runs. Thus
//! its heartbeat renews the lease of the outbox row (CLOACINA-A-0016). The
//! agent acks the push when the reactor stops.
//!
//! A stop is a [`CancelPacket`](cloacina_fleet_protocol::CancelPacket) whose
//! `dispatch_id` is [`reactor_stop_id`].
//!
//! The agent sends each checkpoint of the reactor on its delivery socket
//! (`ClientMessage::ReactorCheckpoint`). The server answers on the same socket
//! (CLOACINA-T-1319). The answer is "stored", or "refused" when the agent is
//! not the owner at that epoch.
//!
//! An agent that can run reactors registers [`REACTOR_JOB_CAPABILITY`]. The
//! server assigns reactors only to such an agent. Thus an agent of an older
//! release never gets a start.

use serde::{Deserialize, Serialize};

use crate::reactor::limits::ReactorLimits;
use cloacina_fleet_protocol::ArtifactRef;
use cloacina_workflow_plugin::types::AccumulatorConfig;
use cloacina_workflow_plugin::{GraphPackageMetadata, ReactorPackageMetadata};

/// The substrate push `kind` of a [`ReactorStartPacket`].
pub const REACTOR_PACKET_KIND: &str = "agent_reactor";

/// The capability an agent registers when it can run reactors.
pub const REACTOR_JOB_CAPABILITY: &str = "job:reactor";

/// Start one reactor on the agent, as its owner at `epoch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactorStartPacket {
    /// The version of the agent protocol of the packet.
    pub protocol_version: u32,
    /// The tenant scope (as in `WorkPacket::tenant_id`).
    pub tenant_id: Option<String>,
    /// The name of the reactor.
    pub reactor_name: String,
    /// The epoch of the owner. The server refuses a checkpoint of an older epoch.
    /// The agent ignores a start whose epoch is not above the one it runs.
    pub epoch: i64,
    /// The packages that take part: the one that declares the reactor, and
    /// each one with a graph bound to it.
    pub packages: Vec<ReactorPackagePart>,
    /// The memory limit of the worker process. Absent: the default share of
    /// the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// The point where the reactor starts (CLOACINA-T-1319). It is the base64
    /// of the last checkpoint that the server stored, from this owner or the
    /// owner before. The server adds it when it sends the start on the socket
    /// of the agent. Thus a start that the server sends again has the
    /// checkpoint of that time. Absent: the server has no checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    /// The size limits that the worker process applies (CLOACINA-T-1327): the
    /// settings of the server. Absent: the defaults.
    #[serde(default)]
    pub limits: ReactorLimits,
}

/// What one package gives to a reactor. The agent has only the library of the
/// package. Thus the server sends the parts of the stored package document and
/// of the manifest that the load needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactorPackagePart {
    /// The name of the package.
    pub package_name: String,
    /// The build of the package.
    pub artifact: ArtifactRef,
    /// `"rust"` (or absent) or `"python"`, as in `WorkPacket::language`.
    #[serde(default)]
    pub language: Option<String>,
    /// The declaration of the reactor, when this package declares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactor: Option<ReactorPackageMetadata>,
    /// The graph of the package, when the package binds it to the reactor. The
    /// server already applied the accumulator settings and the input strategy
    /// of the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<GraphPackageMetadata>,
    /// The accumulator settings of the manifest, for the declaration of the reactor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accumulator_overrides: Vec<AccumulatorConfig>,
    /// A Python package: the module its import starts from
    /// (CLOACINA-T-1322).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_module: Option<String>,
}

/// The start of the substrate push `kind` of an event for an accumulator of
/// a reactor that runs on an agent (CLOACINA-T-1320). The name of the reactor
/// follows it ([`reactor_event_kind`]). Thus the server can move the open
/// events of one reactor to its new owner with one statement.
pub const REACTOR_EVENT_KIND_PREFIX: &str = "agent_reactor_event:";

/// The push `kind` of an event for an accumulator of `reactor`.
pub fn reactor_event_kind(reactor: &str) -> String {
    format!("{REACTOR_EVENT_KIND_PREFIX}{reactor}")
}

/// The start of the push `kind` of a command for a reactor that runs on an
/// agent (CLOACINA-T-1321): fire, pause, resume. The name of the reactor
/// follows it. The payload is the JSON of a `ReactorCommand`. The agent gives
/// it to the worker process of the reactor and acks the push.
pub const REACTOR_COMMAND_KIND_PREFIX: &str = "agent_reactor_command:";

/// The push `kind` of a command for `reactor`.
pub fn reactor_command_kind(reactor: &str) -> String {
    format!("{REACTOR_COMMAND_KIND_PREFIX}{reactor}")
}

/// The recipient of the events of a reactor that has no owner agent now.
/// Nothing connects as this recipient, so the rows wait. The server moves them
/// to the owner when the reactor gets one.
pub fn reactor_hold_recipient(reactor: &str) -> String {
    format!("reactor-hold:{reactor}")
}

/// One event for an accumulator of a reactor that runs on an agent. The agent
/// gives it to the worker process of the reactor. It acks the push only after
/// the server stores a checkpoint that includes the event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactorEventPacket {
    /// The name of the accumulator that gets the event.
    pub accumulator: String,
    /// The base64 of the event's bytes.
    pub data: String,
}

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
                entry_module: None,
            }],
            memory_bytes: None,
            checkpoint: None,
            limits: ReactorLimits {
                value_max_bytes: 100,
                checkpoint_warn_bytes: 200,
                checkpoint_max_bytes: 0,
                queue_max_bytes: 400,
            },
        };
        let json = serde_json::to_string(&packet).unwrap();
        let back: ReactorStartPacket = serde_json::from_str(&json).unwrap();
        assert_eq!(back.stop_id(), "reactor:acme:rx:3");
        assert_eq!(back.packages[0].artifact.digest, "abc");
        assert_eq!(back.limits, packet.limits);
        assert_eq!(reactor_stop_id(None, "rx", 1), "reactor::rx:1");
    }

    /// CLOACINA-T-1327: a start with no limits has the defaults.
    #[test]
    fn a_start_packet_with_no_limits_has_the_defaults() {
        let json = r#"{"protocol_version":1,"tenant_id":null,"reactor_name":"rx","epoch":1,"packages":[]}"#;
        let packet: ReactorStartPacket = serde_json::from_str(json).unwrap();
        assert_eq!(packet.limits, ReactorLimits::default());
        assert_eq!(packet.limits.value_max_bytes, 8 * 1024);
    }
}
