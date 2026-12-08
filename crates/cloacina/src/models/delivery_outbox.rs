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

//! Delivery Outbox Model
//!
//! Domain types for the delivery outbox (spec CLOACINA-D-0012, decision
//! CLOACINA-A-0006). The outbox is the durable push channel between services.
//! It keeps a record of each ack.
//!
//! The old `task_outbox` was a claim queue for competing consumers, and a
//! claim deleted its row. CLOACINA-T-0914 removed it. A delivery-outbox row
//! names one recipient and carries a payload. The row stays until the
//! recipient acks it. At runtime, the outbox runs only on PostgreSQL.

use crate::database::universal_types::UniversalTimestamp;
use serde::{Deserialize, Serialize};

/// Delivery lifecycle of an outbox row.
///
/// `Pending` → `Delivered` (pushed to the recipient, ack not yet in) → `Acked`
/// (the recipient confirmed receipt). `Delivered` → `Pending` is the
/// redelivery path of the sweeper and of a reconnect (CLOACINA-T-0628 / CLOACINA-T-0627).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeliveryState {
    Pending,
    Delivered,
    Acked,
}

impl DeliveryState {
    /// String form persisted in the `delivery_state` column.
    pub fn as_str(&self) -> &'static str {
        match self {
            DeliveryState::Pending => "pending",
            DeliveryState::Delivered => "delivered",
            DeliveryState::Acked => "acked",
        }
    }

    /// Parse from the persisted string form.
    pub fn from_db(s: &str) -> Option<DeliveryState> {
        match s {
            "pending" => Some(DeliveryState::Pending),
            "delivered" => Some(DeliveryState::Delivered),
            "acked" => Some(DeliveryState::Acked),
            _ => None,
        }
    }

    /// Whether `self → next` is a permitted transition.
    ///
    /// - `Pending → Delivered`: relay pushed the row.
    /// - `Delivered → Acked`: recipient confirmed.
    /// - `Delivered → Pending`: redelivery (sweeper reclaim / reconnect resync).
    ///
    /// `Acked` is terminal. The function returns false for all other transitions.
    pub fn can_transition_to(self, next: DeliveryState) -> bool {
        use DeliveryState::*;
        matches!(
            (self, next),
            (Pending, Delivered) | (Delivered, Acked) | (Delivered, Pending)
        )
    }
}

/// A delivery-outbox row (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryOutbox {
    /// Primary key that the database increments. It is also the cursor of the replay order.
    pub id: i64,
    /// Addressed recipient key (e.g. `agent:<uuid>`, `exec_events:<exec_id>`).
    pub recipient: String,
    /// Payload discriminator (e.g. `work`, `execution_event`).
    pub kind: String,
    /// Tenant scope, when applicable (matches the server's `Nullable<Text>` tenant id).
    pub tenant_id: Option<String>,
    /// Opaque payload bytes. NOTIFY never carries this — only the row id.
    pub payload: Vec<u8>,
    /// Current delivery lifecycle state (see [`DeliveryState`]).
    pub delivery_state: String,
    /// Number of delivery attempts so far (incremented on each (re)delivery).
    pub delivery_attempts: i32,
    /// When the DAL enqueued the row.
    pub created_at: UniversalTimestamp,
    /// When the relay last pushed the row to the recipient.
    pub delivered_at: Option<UniversalTimestamp>,
    /// When the recipient acked.
    pub acked_at: Option<UniversalTimestamp>,
}

impl DeliveryOutbox {
    /// Typed view of the persisted `delivery_state` string.
    pub fn state(&self) -> Option<DeliveryState> {
        DeliveryState::from_db(&self.delivery_state)
    }
}

/// Structure for enqueuing a new delivery-outbox row.
///
/// `delivery_state` defaults to `pending`, and the DAL sets the counters and
/// timestamps. Callers give only the address and the payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewDeliveryOutbox {
    pub recipient: String,
    pub kind: String,
    pub tenant_id: Option<String>,
    pub payload: Vec<u8>,
}
