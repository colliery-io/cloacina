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

//! Routing reactive events to the replica that owns the reactor
//! (CLOACI-T-0851, [`ADR CLOACI-A-0012`] Decision item 2).
//!
//! # How this works, and why there is no roster
//!
//! Under per-reactor leadership only ONE replica runs a given reactor and its
//! accumulators. An event injected over WS/REST lands on whichever replica
//! terminated the connection, which is frequently not the owner.
//!
//! Rather than discovering the owner's address and forwarding point-to-point,
//! a non-owner writes the event to the **delivery outbox** addressed to the
//! accumulator. Every replica's relay drains that outbox and hands rows to its
//! sinks; the sink below tries to deliver into the LOCAL endpoint registry and
//! answers [`DeliveryOutcome::NoRoute`] when it cannot. The row then stays
//! pending for another replica's relay or the sweeper.
//!
//! **The endpoint registry IS the routing table.** A replica has an accumulator
//! registered if and only if it runs the reactor hosting it — which, under
//! leadership, means it owns it. So "can I deliver this?" needs no ownership
//! query, no lock check, and no roster of peers: it is exactly "do I have this
//! accumulator". That also means routing cannot disagree with ownership, since
//! there is only one fact being consulted rather than two that could drift.
//!
//! This is the mechanism the delivery substrate was built for —
//! `DeliveryOutcome::NoRoute` already documents itself as "how
//! connection-ownership routing falls out without the relay needing a roster".
//! Reactive events are simply another addressed recipient alongside
//! `agent:<uuid>` and `exec_events:<exec_id>`.

use crate::delivery::{DeliveryError, DeliveryOutcome, DeliverySink};
use crate::models::delivery_outbox::DeliveryOutbox;

/// `kind` discriminator for reactive-event rows.
pub const REACTOR_EVENT_KIND: &str = "reactor_event";

/// Recipient prefix for an accumulator-addressed row.
const ACCUMULATOR_RECIPIENT_PREFIX: &str = "accumulator:";

/// Build the outbox `recipient` key for an accumulator.
///
/// The tenant is NOT encoded here: outbox rows carry `tenant_id` as its own
/// column, and duplicating it in the recipient string would create two
/// spellings of one scope that could disagree.
pub fn accumulator_recipient(accumulator_name: &str) -> String {
    format!("{ACCUMULATOR_RECIPIENT_PREFIX}{accumulator_name}")
}

/// Parse an accumulator recipient key, returning `None` for rows addressed to
/// anything else.
///
/// Returning `None` rather than erroring matters: every replica's relay hands
/// EVERY pending row to EVERY sink, so this sink constantly sees rows belonging
/// to other subsystems. Those are not errors and must not be logged as such.
pub fn parse_accumulator_recipient(recipient: &str) -> Option<&str> {
    recipient.strip_prefix(ACCUMULATOR_RECIPIENT_PREFIX)
}

/// Delivers reactive events into this replica's accumulators, when it has them.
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
            Ok(_) => Ok(DeliveryOutcome::Delivered),
            // Registered, but no channel took the event (each is full or
            // closed). Not delivered: the row stays pending and is tried again,
            // not dropped (CLOACINA-T-1478).
            Err(super::registry::RegistryError::AccumulatorSendFailed { .. }) => {
                Ok(DeliveryOutcome::NoRoute)
            }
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

/// Where an inject ended up. Distinguishing these matters to callers: an
/// operator injecting an event wants to know it was accepted, and "handed to
/// another replica" is a different (and slower) success from "delivered here".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectOutcome {
    /// Delivered into a local accumulator on this replica.
    Local(usize),
    /// This replica does not host the accumulator, so the event was written to
    /// the delivery outbox for the owning replica to pick up.
    Forwarded,
}

/// Inject an event, forwarding to the owning replica when this one does not
/// host the accumulator.
///
/// This is the producer half of [`AccumulatorDeliverySink`]. Together they mean
/// an event injected anywhere reaches the single replica that owns the reactor.
///
/// The event also goes to the outbox when this replica hosts the accumulator
/// and no channel takes it (each is full or closed). Then the function logs a
/// warning, and the owner's relay delivers the event when there is room
/// (CLOACINA-T-1478).
///
/// `dal` is `None` for embedded / single-replica deployments, where there is no
/// outbox and no peer to forward to. There, a missing accumulator returns
/// `AccumulatorNotFound`, and a full one returns `AccumulatorSendFailed`. Do
/// not tell a deployment with nowhere to forward to that its event was
/// "forwarded".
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
        Ok(n) => Ok(InjectOutcome::Local(n)),
        // Either not hosted here, or hosted but no channel took the event.
        // Both mean the event has NOT been consumed on this replica, so it
        // must go to the outbox rather than be reported as accepted.
        Err(
            e @ (super::registry::RegistryError::AccumulatorNotFound(_)
            | super::registry::RegistryError::AccumulatorSendFailed { .. }),
        ) => {
            let Some(dal) = dal else {
                // No outbox: embedded/single-replica. The original error is the
                // truthful answer.
                return Err(e);
            };
            let full = matches!(
                e,
                super::registry::RegistryError::AccumulatorSendFailed { .. }
            );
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
            if full {
                tracing::warn!(
                    accumulator = %name,
                    tenant = ?tenant_id,
                    "accumulator channels full; forwarded event to the outbox (CLOACINA-T-1478)"
                );
            } else {
                tracing::debug!(
                    accumulator = %name,
                    tenant = ?tenant_id,
                    "accumulator not hosted here; forwarded event to the owning replica via the outbox"
                );
            }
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

    /// Rows belonging to other subsystems share the outbox. Mistaking one for a
    /// malformed accumulator recipient would turn routine traffic into errors.
    #[test]
    fn other_subsystems_recipients_are_not_ours() {
        assert_eq!(parse_accumulator_recipient("agent:abc-123"), None);
        assert_eq!(parse_accumulator_recipient("exec_events:xyz"), None);
        assert_eq!(parse_accumulator_recipient(""), None);
    }

    /// An accumulator name containing the prefix must not confuse the parser.
    #[test]
    fn only_the_leading_prefix_is_stripped() {
        let r = accumulator_recipient("accumulator:weird");
        assert_eq!(parse_accumulator_recipient(&r), Some("accumulator:weird"));
    }

    /// A DAL on its own in-memory SQLite database, with the migrations run.
    #[cfg(feature = "sqlite")]
    async fn unique_dal() -> crate::dal::unified::DAL {
        let url = format!(
            "file:reactor_routing_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = crate::database::Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        crate::dal::unified::DAL::new(db)
    }

    /// A registry with the accumulator `alpha` on one channel of room 1,
    /// already full. Keep the receiver: dropping it closes the channel.
    async fn full_accumulator() -> (
        super::super::registry::EndpointRegistry,
        tokio::sync::mpsc::Receiver<Vec<u8>>,
    ) {
        let registry = super::super::registry::EndpointRegistry::new();
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        registry
            .register_accumulator(
                &super::super::registry::EndpointOwner::embedded("g"),
                "alpha".to_string(),
                tx,
            )
            .await
            .unwrap();
        registry
            .send_to_accumulator(
                "alpha",
                super::super::registry::EndpointScope::untenanted(),
                vec![0],
            )
            .await
            .unwrap();
        (registry, rx)
    }

    /// CLOACINA-T-1478: when every channel of the accumulator is full, the
    /// event goes to the outbox, not back to the caller as an error.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn an_event_for_a_full_accumulator_goes_to_the_outbox() {
        let (registry, _rx) = full_accumulator().await;
        let dal = unique_dal().await;

        let outcome = inject_event(&registry, Some(&dal), "alpha", None, vec![7])
            .await
            .expect("a full accumulator is not an error when there is an outbox");
        assert_eq!(outcome, InjectOutcome::Forwarded);

        let rows = dal
            .delivery_outbox()
            .list_open_for_recipient(&accumulator_recipient("alpha"), 10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "the event is in the outbox");
        assert_eq!(rows[0].kind, REACTOR_EVENT_KIND);
        assert_eq!(rows[0].payload, vec![7]);
    }

    /// CLOACINA-T-1478: with no outbox (embedded), a full accumulator is an
    /// error that says the send failed, not that the accumulator is missing.
    #[tokio::test]
    async fn with_no_outbox_a_full_accumulator_is_a_send_error() {
        let (registry, _rx) = full_accumulator().await;
        let result = inject_event(&registry, None, "alpha", None, vec![7]).await;
        assert!(
            matches!(
                result,
                Err(super::super::registry::RegistryError::AccumulatorSendFailed { .. })
            ),
            "got {result:?}"
        );
    }

    /// CLOACINA-T-1478: the owning replica's sink answers `NoRoute` for a full
    /// accumulator, so the row stays pending and the relay tries it again.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_sink_leaves_an_event_for_a_full_accumulator_pending() {
        let (registry, _rx) = full_accumulator().await;
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(crate::models::delivery_outbox::NewDeliveryOutbox {
                recipient: accumulator_recipient("alpha"),
                kind: REACTOR_EVENT_KIND.to_string(),
                tenant_id: None,
                payload: vec![7],
            })
            .await
            .unwrap();

        let sink = AccumulatorDeliverySink::new(registry);
        let outcome = sink
            .deliver(&row)
            .await
            .expect("a full channel is not a sink error");
        assert_eq!(outcome, DeliveryOutcome::NoRoute);
    }
}
