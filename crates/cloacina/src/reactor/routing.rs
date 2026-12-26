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
pub(crate) const REACTOR_EVENT_KIND: &str = "reactor_event";

/// The prefix of the recipient of a row for an accumulator.
const ACCUMULATOR_RECIPIENT_PREFIX: &str = "accumulator:";

/// Builds the outbox `recipient` key of an accumulator.
///
/// The key does NOT hold the tenant. An outbox row has `tenant_id` in its own
/// column. A second copy in the recipient text gives two forms of one scope,
/// and they can disagree.
pub(crate) fn accumulator_recipient(accumulator_name: &str) -> String {
    format!("{ACCUMULATOR_RECIPIENT_PREFIX}{accumulator_name}")
}

/// Reads the accumulator name from a recipient key. Gives `None` for a row
/// with a different recipient.
///
/// `None`, not an error, is necessary. The relay of each replica gives EVERY
/// waiting row to EVERY sink. So this sink sees the rows of other parts of the
/// system all the time. Those rows are not errors, and the sink must not log
/// them as errors.
pub(crate) fn parse_accumulator_recipient(recipient: &str) -> Option<&str> {
    recipient.strip_prefix(ACCUMULATOR_RECIPIENT_PREFIX)
}

/// Delivers the events of a reactor into the accumulators of this replica,
/// when it has them.
pub struct AccumulatorDeliverySink {
    registry: crate::reactor::endpoints::EndpointRegistry,
}

impl AccumulatorDeliverySink {
    /// Makes a sink that delivers into the accumulators of `registry`.
    pub fn new(registry: crate::reactor::endpoints::EndpointRegistry) -> Self {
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
            Some(t) => crate::reactor::endpoints::EndpointScope::tenant(t),
            None => crate::reactor::endpoints::EndpointScope::untenanted(),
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
            Err(crate::reactor::endpoints::EndpointRegistryError::AccumulatorSendFailed {
                ..
            }) => Ok(DeliveryOutcome::NoRoute),
            // We do not host this accumulator, so we are not the owner. This is
            // the ordinary case on every non-owning replica and is exactly what
            // NoRoute means.
            Err(crate::reactor::endpoints::EndpointRegistryError::AccumulatorNotFound(_)) => {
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
/// The event also goes to the outbox when this replica hosts the accumulator
/// and no channel takes it (each is full or closed). Then the function logs a
/// warning, and the relay of the owner delivers the event when there is room
/// (CLOACINA-T-1478).
///
/// `dal` is `None` for embedded use and for one replica. There, no outbox and
/// no peer exist. A missing accumulator then gives `AccumulatorNotFound`, and
/// a full one gives `AccumulatorSendFailed`. A deployment with no peer must not
/// hear that its event was "forwarded".
///
/// # Errors
/// With no `dal`, returns `AccumulatorNotFound` or `AccumulatorSendFailed` when the local send
/// fails.
/// Returns `AccumulatorNotFound` when the write to the outbox fails.
/// Returns `AmbiguousEndpoint` when the name matches in more than one tenant.
pub async fn inject_event(
    registry: &crate::reactor::endpoints::EndpointRegistry,
    dal: Option<&crate::dal::unified::DAL>,
    name: &str,
    tenant_id: Option<&str>,
    bytes: Vec<u8>,
) -> Result<InjectOutcome, crate::reactor::endpoints::EndpointRegistryError> {
    let scope = match tenant_id {
        Some(t) => crate::reactor::endpoints::EndpointScope::tenant(t),
        None => crate::reactor::endpoints::EndpointScope::untenanted(),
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
            e @ (crate::reactor::endpoints::EndpointRegistryError::AccumulatorNotFound(_)
            | crate::reactor::endpoints::EndpointRegistryError::AccumulatorSendFailed { .. }),
        ) => {
            let Some(dal) = dal else {
                // No outbox: embedded/single-replica. The original error is the
                // truthful answer.
                return Err(e);
            };
            let full = matches!(
                e,
                crate::reactor::endpoints::EndpointRegistryError::AccumulatorSendFailed { .. }
            );
            let row = crate::models::delivery_outbox::NewDeliveryOutbox {
                recipient: accumulator_recipient(name),
                kind: REACTOR_EVENT_KIND.to_string(),
                tenant_id: tenant_id.map(|t| t.to_string()),
                payload: bytes,
            };
            dal.delivery_outbox().enqueue(row).await.map_err(|e| {
                crate::reactor::endpoints::EndpointRegistryError::AccumulatorNotFound(format!(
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
        crate::reactor::endpoints::EndpointRegistry,
        tokio::sync::mpsc::Receiver<Vec<u8>>,
    ) {
        let registry = crate::reactor::endpoints::EndpointRegistry::new();
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        registry
            .register_accumulator(
                &crate::reactor::endpoints::EndpointOwner::embedded("g"),
                "alpha".to_string(),
                tx,
            )
            .await
            .unwrap();
        registry
            .send_to_accumulator(
                "alpha",
                crate::reactor::endpoints::EndpointScope::untenanted(),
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
                Err(crate::reactor::endpoints::EndpointRegistryError::AccumulatorSendFailed { .. })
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
