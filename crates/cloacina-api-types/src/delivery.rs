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

//! Shared WebSocket envelope for the interservice communication substrate
//! (COLLIERY-I-0114 / CLOACINA-D-0012, task CLOACINA-T-0627; moved here from
//! `cloacina::delivery::envelope` in CLOACINA-T-0642).
//!
//! Each WebSocket consumer of the substrate reads this one versioned
//! envelope. The consumers are the CLI execution events (CLOACINA-T-0629) and the
//! agent protocol of the fleet (CLOACINA-T-0631 / COLLIERY-I-0113).
//!
//! ## Wire format
//!
//! Both directions use JSON text frames. Each payload is **base64 of the
//! bytes** inside the JSON. The envelope is a serde-tagged enum (`type` field):
//!
//! - Server → recipient: [`ServerMessage`] (`welcome`, `push`).
//! - Recipient → server: [`ClientMessage`] (`hello`, `ack`).
//!
//! ## Idempotency contract
//!
//! Delivery is **at-least-once** (NFR-1.1.2). A recipient can get the same
//! `push` more than once when it disconnects and connects again. A recipient
//! must be idempotent on row `id`.
//!
//! ## Resync model
//!
//! When a recipient connects again, the server sets each `delivered` row of
//! the authenticated `(recipient, tenant)` back to `pending`. Then it wakes
//! the relay, which pushes the rows again through the normal sink path. The
//! protocol has no separate resync frames: the recipient sees `push`
//! messages after `welcome`. The `Hello.since_id` field is only a hint for a
//! future catch-up from a cursor; v1 ignores it.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};

/// Wire-protocol version of the substrate envelope. It goes up on each change
/// that breaks backward compatibility. Each frame carries it, so that a peer
/// can negotiate or refuse.
pub const DELIVERY_PROTOCOL_VERSION: u32 = 1;

/// Server → recipient frames.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// The first frame of a new connection. It gives the negotiated protocol
    /// version. It also gives, for information, the highest row id that the
    /// server knows at connect time. The recipient uses it to size its dedup
    /// window.
    Welcome {
        /// The version of the envelope protocol: [`DELIVERY_PROTOCOL_VERSION`].
        protocol_version: u32,
        /// The highest outbox row id that the server knows. The server of v1
        /// sends 0.
        max_known_id: i64,
    },
    /// A delivery-outbox row for this recipient. `payload_b64` is the base64
    /// of the raw bytes of `delivery_outbox.payload`.
    Push {
        /// The version of the envelope protocol: [`DELIVERY_PROTOCOL_VERSION`].
        protocol_version: u32,
        /// The id of the outbox row. The recipient acks this id.
        id: i64,
        /// The kind of the row, for example `work` or `reactor_event`.
        kind: String,
        /// The recipient that the row names, for example `agent:<id>`.
        recipient: String,
        /// The tenant of the row, or `None` for a row of no tenant.
        tenant_id: Option<String>,
        /// The base64 of the payload bytes.
        payload_b64: String,
    },
    /// The answer to a [`ClientMessage::ReactorCheckpoint`] that the server
    /// stored (CLOACINA-T-1319).
    ReactorCheckpointStored {
        /// The version of the envelope protocol: [`DELIVERY_PROTOCOL_VERSION`].
        protocol_version: u32,
        /// The name of the reactor.
        reactor_name: String,
        /// The epoch of the checkpoint that the server stored.
        epoch: i64,
        /// The version that the server keeps now.
        version: u64,
    },
    /// The answer to a [`ClientMessage::ReactorCheckpoint`] of an agent that
    /// is not the owner of the reactor at that epoch. The server stores
    /// nothing, and the agent stops the reactor.
    ReactorCheckpointRefused {
        /// The version of the envelope protocol: [`DELIVERY_PROTOCOL_VERSION`].
        protocol_version: u32,
        /// The name of the reactor.
        reactor_name: String,
        /// The epoch of the checkpoint that the server refused.
        epoch: i64,
    },
}

impl ServerMessage {
    /// Build a `push` frame, base64-encoding the raw payload bytes.
    pub fn push(
        id: i64,
        kind: impl Into<String>,
        recipient: impl Into<String>,
        tenant_id: Option<String>,
        payload: &[u8],
    ) -> Self {
        ServerMessage::Push {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            id,
            kind: kind.into(),
            recipient: recipient.into(),
            tenant_id,
            payload_b64: BASE64.encode(payload),
        }
    }

    /// Decode the `payload_b64` of a [`ServerMessage::Push`].
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeError::WrongVariant`] when the message is not a
    /// `Push`, and [`EnvelopeError::Base64`] when `payload_b64` is not valid
    /// base64.
    pub fn decode_push_payload(&self) -> Result<Vec<u8>, EnvelopeError> {
        match self {
            ServerMessage::Push { payload_b64, .. } => BASE64
                .decode(payload_b64)
                .map_err(|e| EnvelopeError::Base64(e.to_string())),
            _ => Err(EnvelopeError::WrongVariant("Push")),
        }
    }
}

/// Recipient → server frames.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// An optional frame at connect time. `since_id` is a cursor hint. A
    /// future catch-up can use it to skip the rows that the recipient acked.
    /// The server of v1 ignores it. It sets `delivered` → `pending`, and the
    /// relay sends the rows again.
    Hello {
        /// The version of the envelope protocol: [`DELIVERY_PROTOCOL_VERSION`].
        protocol_version: u32,
        /// The last row id that the recipient acked. The server of v1 ignores
        /// it.
        since_id: Option<i64>,
    },
    /// Recipient confirms it has processed row `id`. Idempotent.
    Ack {
        /// The version of the envelope protocol: [`DELIVERY_PROTOCOL_VERSION`].
        protocol_version: u32,
        /// The id of the outbox row that the recipient processed.
        id: i64,
    },
    /// The checkpoint of a reactor that an agent runs (CLOACINA-T-1319,
    /// CLOACINA-A-0024). It holds all the state of the reactor and its
    /// accumulators, and the firings since the checkpoint before. The server
    /// stores it only when the agent of the connection is the owner of the
    /// reactor at `epoch`, and answers with
    /// [`ServerMessage::ReactorCheckpointStored`] or
    /// [`ServerMessage::ReactorCheckpointRefused`]. An agent sends it only
    /// after a server sent it a start of a reactor.
    ReactorCheckpoint {
        /// The version of the envelope protocol: [`DELIVERY_PROTOCOL_VERSION`].
        protocol_version: u32,
        /// The name of the reactor.
        reactor_name: String,
        /// The ownership epoch of the reactor that the agent holds.
        epoch: i64,
        /// The agent's count of this checkpoint: it rises with each one.
        version: u64,
        /// Base64 of the state.
        state: String,
        /// The firings of the reactor since the checkpoint before.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        firings: Vec<ReactorFiring>,
    },
    /// What an agent reports of a reactor it runs (CLOACINA-T-1321): the
    /// health, the counters and the state the reactor API shows, as JSON
    /// text. The server keeps the last one of the owner at `epoch`. The
    /// server sends no answer.
    ReactorStatus {
        /// The version of the envelope protocol: [`DELIVERY_PROTOCOL_VERSION`].
        protocol_version: u32,
        /// The name of the reactor.
        reactor_name: String,
        /// The ownership epoch of the reactor that the agent holds.
        epoch: i64,
        /// The status of the reactor, as JSON text.
        status: String,
    },
    /// The metrics that the worker process of a reactor recorded since the
    /// frame before (CLOACINA-T-1367), as JSON text. They are the increases
    /// of its counters, the values of its gauges and the observations of its
    /// histograms. The server records them as its own metrics when the agent
    /// is the owner at `epoch`. An agent sends each one time. The server
    /// sends no answer.
    ReactorMetrics {
        /// The version of the envelope protocol: [`DELIVERY_PROTOCOL_VERSION`].
        protocol_version: u32,
        /// The name of the reactor.
        reactor_name: String,
        /// The ownership epoch of the reactor that the agent holds.
        epoch: i64,
        /// The metrics of the worker process, as JSON text.
        metrics: String,
    },
}

/// One firing of a reactor that runs on an agent, sent with a checkpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReactorFiring {
    /// The name of the reactor that fired.
    pub reactor: String,
    /// The inputs of the firing, for the workflows subscribed to the reactor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Vec<u8>>,
    /// When the reactor fired (Unix milliseconds).
    pub fired_at_unix_ms: i64,
}

/// Errors of the decode or encode of a substrate envelope frame.
#[derive(Debug, thiserror::Error)]
pub enum EnvelopeError {
    /// The message is not the variant that the caller expects. The value
    /// names the expected variant.
    #[error("expected envelope variant {0}")]
    WrongVariant(&'static str),
    /// The payload is not valid base64.
    #[error("invalid base64 payload: {0}")]
    Base64(String),
    /// The frame is not a valid JSON envelope.
    #[error("invalid JSON envelope: {0}")]
    Json(#[from] serde_json::Error),
    /// The frame has a protocol version that this side does not support.
    #[error("unsupported protocol_version: got {got}, supports {supported}")]
    UnsupportedVersion {
        /// The version in the frame.
        got: u32,
        /// The version that this side supports.
        supported: u32,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn welcome_round_trips_as_json() {
        let msg = ServerMessage::Welcome {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            max_known_id: 42,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"welcome\""));
        let back: ServerMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn push_round_trips_with_base64_payload() {
        let payload = b"\x00\xffhello".to_vec();
        let msg = ServerMessage::push(7, "work", "agent:abc", Some("t1".to_string()), &payload);
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"push\""));
        let back: ServerMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.decode_push_payload().unwrap(), payload);
    }

    #[test]
    fn ack_and_hello_round_trip() {
        let ack = ClientMessage::Ack {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            id: 99,
        };
        let json = serde_json::to_string(&ack).unwrap();
        assert!(json.contains("\"type\":\"ack\""));
        assert_eq!(serde_json::from_str::<ClientMessage>(&json).unwrap(), ack);

        let hello = ClientMessage::Hello {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            since_id: Some(10),
        };
        let json = serde_json::to_string(&hello).unwrap();
        assert!(json.contains("\"type\":\"hello\""));
        assert_eq!(serde_json::from_str::<ClientMessage>(&json).unwrap(), hello);

        // `since_id: None` should serialize as `null` and round-trip.
        let hello_none = ClientMessage::Hello {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            since_id: None,
        };
        let json = serde_json::to_string(&hello_none).unwrap();
        assert_eq!(
            serde_json::from_str::<ClientMessage>(&json).unwrap(),
            hello_none
        );
    }

    #[test]
    fn reactor_metrics_round_trip() {
        let frame = ClientMessage::ReactorMetrics {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            reactor_name: "rx".to_string(),
            epoch: 3,
            metrics: "{}".to_string(),
        };
        let json = serde_json::to_string(&frame).unwrap();
        assert!(json.contains("\"type\":\"reactor_metrics\""));
        assert_eq!(serde_json::from_str::<ClientMessage>(&json).unwrap(), frame);
    }

    #[test]
    fn decode_push_payload_rejects_wrong_variant() {
        let msg = ServerMessage::Welcome {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            max_known_id: 0,
        };
        assert!(matches!(
            msg.decode_push_payload(),
            Err(EnvelopeError::WrongVariant("Push"))
        ));
    }
}
