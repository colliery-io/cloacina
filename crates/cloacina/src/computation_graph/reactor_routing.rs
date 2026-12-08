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

//! Sends the events of a reactor to the replica that owns the reactor
//! (CLOACINA-A-0012, decision item 2).
//!
//! # How this works, and why there is no roster
//!
//! When each reactor has one owner, only ONE replica runs a reactor and its
//! accumulators. An event that comes in over WebSocket or REST arrives at the
//! replica that holds the connection. That replica is often not the owner.
//!
//! A replica that is not the owner does not find the address of the owner and
//! send the event to it. It writes the event to the **delivery outbox**, with
//! the accumulator as the recipient. The relay of each replica drains that
//! outbox and gives the rows to its sinks. The sink below tries to deliver into
//! the LOCAL endpoint registry. When it cannot, it answers
//! [`DeliveryOutcome::NoRoute`]. The row then waits for the relay of another
//! replica, or for the sweeper.
//!
//! **The endpoint registry IS the routing table.** A replica has an
//! accumulator in its registry only when it runs the reactor of that
//! accumulator. With one owner per reactor, that means that it owns the
//! reactor. So "can I deliver this?" needs no ownership query, no lock check
//! and no roster of peers. It is the same as "do I have this accumulator".
//! Routing cannot disagree with ownership, because it reads one fact, not
//! two.
//!
//! The delivery substrate exists for this. `DeliveryOutcome::NoRoute` is how
//! the substrate routes to the owner of a connection with no roster in the
//! relay. The events of a reactor are one more recipient, beside `agent:<uuid>` and
//! `exec_events:<exec_id>`.

use crate::delivery::{DeliveryError, DeliveryOutcome, DeliverySink};
use crate::models::delivery_outbox::DeliveryOutbox;

/// The `kind` of an outbox row that holds an event for an accumulator.
pub const REACTOR_EVENT_KIND: &str = "reactor_event";

/// The prefix of the recipient of a row for an accumulator.
const ACCUMULATOR_RECIPIENT_PREFIX: &str = "accumulator:";

/// Builds the outbox `recipient` key of an accumulator.
///
/// The key does NOT hold the tenant. An outbox row has `tenant_id` in its own
/// column. A second copy in the recipient text gives two forms of one scope,
/// and they can disagree.
pub fn accumulator_recipient(accumulator_name: &str) -> String {
    format!("{ACCUMULATOR_RECIPIENT_PREFIX}{accumulator_name}")
}

/// Reads the accumulator name from a recipient key. Gives `None` for a row
/// with a different recipient.
///
/// `None`, not an error, is necessary. The relay of each replica gives EVERY
/// waiting row to EVERY sink. So this sink sees the rows of other parts of the
/// system all the time. Those rows are not errors, and the sink must not log
/// them as errors.
pub fn parse_accumulator_recipient(recipient: &str) -> Option<&str> {
    recipient.strip_prefix(ACCUMULATOR_RECIPIENT_PREFIX)
}

/// Delivers the events of a reactor into the accumulators of this replica,
/// when it has them.
pub struct AccumulatorDeliverySink {
    registry: super::registry::EndpointRegistry,
}

impl AccumulatorDeliverySink {
    pub fn new(registry: super::registry::EndpointRegistry) -> Self {
        Self { registry }
    }
}

#[async_trait::async_trait]
impl DeliverySink for AccumulatorDeliverySink {
    async fn deliver(&self, row: &DeliveryOutbox) -> Result<DeliveryOutcome, DeliveryError> {
        // Not ours. NoRoute, not an error — see parse_accumulator_recipient.
        if row.kind != REACTOR_EVENT_KIND {
            return Ok(DeliveryOutcome::NoRoute);
        }
        let Some(name) = parse_accumulator_recipient(&row.recipient) else {
            return Ok(DeliveryOutcome::NoRoute);
        };

        let scope = match row.tenant_id.as_deref() {
            Some(t) => super::registry::EndpointScope::tenant(t),
            None => super::registry::EndpointScope::untenanted(),
        };

        match self
            .registry
            .send_to_accumulator(name, scope, row.payload.clone())
            .await
        {
            // Delivered locally: this replica owns the reactor hosting it.
            Ok(n) if n > 0 => Ok(DeliveryOutcome::Delivered),
            // Registered but nothing accepted it. Treat as NOT delivered so the
            // row is retried rather than silently dropped — an event that
            // vanishes between replicas is precisely the split-buffer failure
            // this routing exists to prevent.
            Ok(_) => Ok(DeliveryOutcome::NoRoute),
            // We do not host this accumulator, so we are not the owner. This is
            // the ordinary case on every non-owning replica and is exactly what
            // NoRoute means.
            Err(super::registry::RegistryError::AccumulatorNotFound(_)) => {
                Ok(DeliveryOutcome::NoRoute)
            }
            // Ambiguity is a real misconfiguration (the same accumulator name
            // resolvable in multiple tenants) and must not be silently retried
            // forever as though it were a routing miss.
            Err(e) => Err(DeliveryError::Sink(e.to_string())),
        }
    }
}

/// Where an inject went. Callers need the difference. An operator who injects
/// an event wants to know that the system took it. "Given to another replica"
/// is a different, slower success than "delivered here".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectOutcome {
    /// The event went into an accumulator on this replica.
    Local(usize),
    /// This replica does not have the accumulator. So it wrote the event to
    /// the delivery outbox, where the owner replica takes it.
    Forwarded,
}

/// Injects an event. When this replica does not have the accumulator, it
/// sends the event on to the owner replica.
///
/// This is the producer half of [`AccumulatorDeliverySink`]. With the two, an
/// event that comes in at any replica gets to the one replica that owns the
/// reactor.
///
/// `dal` is `None` for embedded use and for one replica. There, no outbox and
/// no peer exist. A missing accumulator is then a real error, and the call
/// gives it back with no change. A deployment with no peer must not hear that
/// its event was "forwarded".
pub async fn inject_event(
    registry: &super::registry::EndpointRegistry,
    dal: Option<&crate::dal::unified::DAL>,
    name: &str,
    tenant_id: Option<&str>,
    bytes: Vec<u8>,
) -> Result<InjectOutcome, super::registry::RegistryError> {
    let scope = match tenant_id {
        Some(t) => super::registry::EndpointScope::tenant(t),
        None => super::registry::EndpointScope::untenanted(),
    };

    match registry
        .send_to_accumulator(name, scope, bytes.clone())
        .await
    {
        Ok(n) if n > 0 => Ok(InjectOutcome::Local(n)),
        // Either not hosted here, or hosted but nothing accepted. Both mean the
        // event has NOT been consumed on this replica, so it must go to the
        // outbox rather than be reported as accepted.
        Ok(_) | Err(super::registry::RegistryError::AccumulatorNotFound(_)) => {
            let Some(dal) = dal else {
                // No outbox: embedded/single-replica. The original error is the
                // truthful answer.
                return Err(super::registry::RegistryError::AccumulatorNotFound(
                    name.to_string(),
                ));
            };
            let row = crate::models::delivery_outbox::NewDeliveryOutbox {
                recipient: accumulator_recipient(name),
                kind: REACTOR_EVENT_KIND.to_string(),
                tenant_id: tenant_id.map(|t| t.to_string()),
                payload: bytes,
            };
            dal.delivery_outbox().enqueue(row).await.map_err(|e| {
                super::registry::RegistryError::AccumulatorNotFound(format!(
                    "{name}: not hosted here and forwarding to the owning replica failed: {e}"
                ))
            })?;
            tracing::debug!(
                accumulator = %name,
                tenant = ?tenant_id,
                "accumulator not hosted here; forwarded event to the owning replica via the outbox"
            );
            Ok(InjectOutcome::Forwarded)
        }
        // Ambiguity is a misconfiguration, not a routing miss — forwarding it
        // would just relocate the ambiguity to another replica.
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipient_round_trips() {
        let r = accumulator_recipient("sensor_window");
        assert_eq!(r, "accumulator:sensor_window");
        assert_eq!(parse_accumulator_recipient(&r), Some("sensor_window"));
    }

    /// The rows of other parts of the system share the outbox. If the parser
    /// took one as a bad accumulator recipient, usual traffic becomes errors.
    #[test]
    fn other_subsystems_recipients_are_not_ours() {
        assert_eq!(parse_accumulator_recipient("agent:abc-123"), None);
        assert_eq!(parse_accumulator_recipient("exec_events:xyz"), None);
        assert_eq!(parse_accumulator_recipient(""), None);
    }

    /// An accumulator name that contains the prefix must not confuse the
    /// parser.
    #[test]
    fn only_the_leading_prefix_is_stripped() {
        let r = accumulator_recipient("accumulator:weird");
        assert_eq!(parse_accumulator_recipient(&r), Some("accumulator:weird"));
    }
}
