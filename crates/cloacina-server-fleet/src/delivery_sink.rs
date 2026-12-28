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

//! The WebSocket delivery sink of the substrate for communication between
//! services (COLLIERY-I-0114 / CLOACINA-T-0627). It is the link in `cloacina-server`
//! between the relay, which knows no transports, and the live WS connections
//! of the recipients.
//!
//! Wiring: the [`cloacina::delivery::DeliveryRelay`] of each replica gets an
//! `Arc<WsDeliverySink>`. The relay drains `pending` rows and calls
//! `sink.deliver(row)`. The sink looks for the `(recipient, tenant_id)` of the
//! row in its registry. When a WS handler for that key has a connection now,
//! the push goes into its mpsc channel, and the relay marks the row
//! `delivered`.
//!
//! When no handler has a connection, the sink returns
//! [`DeliveryOutcome::NoRoute`], and the row stays `pending`. The relay of a
//! different replica handles it after a NOTIFY wakes it, or the safety-net
//! sweeper of CLOACINA-T-0628 does. This is the routing by connection ownership of
//! [[CLOACINA-A-0006]], with no roster.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use cloacina::delivery::{DeliveryError, DeliveryOutcome, DeliverySink, ServerMessage};
use cloacina::models::delivery_outbox::DeliveryOutbox;
use tokio::sync::mpsc;
use tracing::debug;

/// The depth of the mpsc channel of each connection. It has a limit, so a
/// stalled recipient applies backpressure. Then `try_send` returns `Full`, and
/// the row stays `pending` for the next wake or sweeper retry. Without the
/// limit, the relay buffer could grow with no end.
const CHANNEL_DEPTH: usize = 32;

/// The composite registry key. `tenant_id` is `Option<String>`, because the
/// `delivery_outbox.tenant_id` column can be null for global rows.
type Key = (String, Option<String>);

/// Identifies one registered connection, so that a handler that exits removes
/// its own entry and never the entry of a connection that replaced it
/// (CLOACINA-T-0952).
pub(crate) type ConnectionId = u64;

/// Recipients whose frames go to each subscriber with a connection
/// (CLOACINA-T-0952, CLOACINA-T-1051). The rule for each recipient kind is
/// [`cloacina::security::ownership::RecipientKind::is_shared`]:
///
/// - `ops_metrics:*`: ephemeral snapshots that
///   [`WsDeliverySink::push_direct`] pushes. Thus two browser tabs, or two
///   people of one tenant, can each hold a socket.
/// - `exec_events:<id>`: the events of an execution, which more than one
///   person of the tenant can follow. A second follower does not cut off the
///   first. The rows are durable. Each follower with a connection gets a row
///   at the push, and the first ack settles it.
///
/// Each other recipient has one consumer (`agent:<id>`). Its rows are work
/// for one process, and a newer connection replaces the older one.
pub fn is_broadcast_recipient(recipient: &str) -> bool {
    cloacina::security::ownership::RecipientKind::of(recipient).is_shared()
}

struct Connection {
    id: ConnectionId,
    tx: mpsc::Sender<ServerMessage>,
}

/// The in-memory registry of `(recipient, tenant_id) → connections` for the
/// WS recipients with a connection on this replica now. A key with one
/// consumer holds at most one connection. A broadcast key holds any number.
#[derive(Default)]
pub struct WsDeliverySink {
    by_key: Mutex<HashMap<Key, Vec<Connection>>>,
    next_id: AtomicU64,
}

fn key(recipient: &str, tenant_id: Option<&str>) -> Key {
    (recipient.to_string(), tenant_id.map(|s| s.to_string()))
}

impl WsDeliverySink {
    /// Makes a sink with no connection.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a connection for a recipient. Returns its ID (give it to
    /// [`unregister`](Self::unregister)), and the mpsc receiver on which the
    /// handler waits for pushes.
    ///
    /// For a recipient with one consumer, this replaces a prior connection for
    /// the same key. The older send half drops, `rx.recv()` of the previous
    /// handler returns `None`, and that handler unwinds. For a broadcast
    /// recipient ([`is_broadcast_recipient`]), the function adds the connection
    /// beside the others.
    pub fn register(
        &self,
        recipient: &str,
        tenant_id: Option<&str>,
    ) -> (ConnectionId, mpsc::Receiver<ServerMessage>) {
        let (tx, rx) = mpsc::channel(CHANNEL_DEPTH);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let key = key(recipient, tenant_id);
        let mut g = self.by_key.lock().unwrap_or_else(|e| e.into_inner());
        let conns = g.entry(key.clone()).or_default();
        if !is_broadcast_recipient(recipient) && !conns.is_empty() {
            debug!(
                recipient = %key.0,
                tenant = ?key.1,
                "delivery_sink: replaced existing recipient connection"
            );
            conns.clear();
        }
        conns.push(Connection { id, tx });
        (id, rx)
    }

    /// Removes one connection from the registry. A second call is safe. When a
    /// newer connection replaced this one, the registry no longer holds this one,
    /// and the newer one stays.
    pub fn unregister(&self, recipient: &str, tenant_id: Option<&str>, id: ConnectionId) {
        let key = key(recipient, tenant_id);
        let mut g = self.by_key.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conns) = g.get_mut(&key) {
            conns.retain(|c| c.id != id);
            if conns.is_empty() {
                g.remove(&key);
            }
        }
    }

    /// Whether a recipient has a connection on this replica now. Thus a
    /// publisher can skip ephemeral data that nobody listens for (CLOACINA-T-0718).
    pub fn has_recipient(&self, recipient: &str, tenant_id: Option<&str>) -> bool {
        self.by_key
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key(recipient, tenant_id))
            .is_some_and(|c| !c.is_empty())
    }

    /// The live senders of a key, cloned out of the lock.
    fn senders(
        &self,
        recipient: &str,
        tenant_id: Option<&str>,
    ) -> Vec<(ConnectionId, mpsc::Sender<ServerMessage>)> {
        self.by_key
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key(recipient, tenant_id))
            .map(|c| c.iter().map(|c| (c.id, c.tx.clone())).collect())
            .unwrap_or_default()
    }

    /// Pushes a frame directly to the subscribers of a recipient with a
    /// connection. It skips the durable outbox and the relay (CLOACINA-T-0718).
    /// This is for *ephemeral* snapshot data (operational metrics) that must NOT
    /// collect rows in `delivery_outbox`. The durable path of the substrate is
    /// only for work that the system must not lose (execution events, work
    /// packets).
    ///
    /// Returns `true` if at least one connection got the frame. Returns `false`
    /// if nobody listens (it does nothing) or each channel is full or closed. The
    /// next snapshot replaces a dropped one.
    pub fn push_direct(
        &self,
        recipient: &str,
        tenant_id: Option<&str>,
        msg: ServerMessage,
    ) -> bool {
        let mut any = false;
        for (id, sender) in self.senders(recipient, tenant_id) {
            match sender.try_send(msg.clone()) {
                Ok(()) => any = true,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.unregister(recipient, tenant_id, id);
                }
                Err(mpsc::error::TrySendError::Full(_)) => {}
            }
        }
        any
    }

    /// The agents with a connection on this replica (CLOACINA-T-1190): the agent
    /// ID of each `agent:<id>` recipient with a connection, and the tenant of its
    /// registration.
    pub(crate) fn connected_agents(&self) -> Vec<(String, Option<String>)> {
        self.by_key
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, conns)| !conns.is_empty())
            .filter_map(|((recipient, tenant), _)| {
                recipient
                    .strip_prefix(cloacina_fleet_protocol::AGENT_RECIPIENT_PREFIX)
                    .map(|id| (id.to_string(), tenant.clone()))
            })
            .collect()
    }

    /// Closes each connection of a recipient (CLOACINA-T-1190). The send halves
    /// drop, so `rx.recv()` of each handler returns `None`. The handler then ends
    /// and closes its socket. Returns the number of closed connections.
    pub fn close(&self, recipient: &str, tenant_id: Option<&str>) -> usize {
        self.by_key
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key(recipient, tenant_id))
            .map(|conns| conns.len())
            .unwrap_or(0)
    }

    /// The number of registered connections now, for metrics (CLOACINA-T-0628).
    pub fn len(&self) -> usize {
        self.by_key
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(Vec::len)
            .sum()
    }

    /// True when the sink has no connection.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl DeliverySink for WsDeliverySink {
    async fn deliver(&self, row: &DeliveryOutbox) -> Result<DeliveryOutcome, DeliveryError> {
        // A single-consumer key holds one connection. A shared key
        // (`exec_events:<id>`) holds any number: the row goes to each of
        // them, and it counts as delivered when at least one took it.
        let senders = self.senders(&row.recipient, row.tenant_id.as_deref());
        if senders.is_empty() {
            return Ok(DeliveryOutcome::NoRoute);
        }
        let frame = cloacina::delivery::envelope::push_from_row(row);
        let mut delivered = false;
        for (id, sender) in senders {
            match sender.try_send(frame.clone()) {
                Ok(()) => delivered = true,
                // Closed: recipient disconnected between the lookup and the
                // send; drop the stale entry.
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.unregister(&row.recipient, row.tenant_id.as_deref(), id);
                }
                // Full: recipient is slow. With no other taker the row stays
                // pending (backpressure on the relay).
                Err(mpsc::error::TrySendError::Full(_)) => {}
            }
        }
        if delivered {
            Ok(DeliveryOutcome::Delivered)
        } else {
            Ok(DeliveryOutcome::NoRoute)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina::database::universal_types::UniversalTimestamp;

    fn row(recipient: &str, tenant: Option<&str>) -> DeliveryOutbox {
        DeliveryOutbox {
            id: 1,
            recipient: recipient.to_string(),
            kind: "work".to_string(),
            tenant_id: tenant.map(|s| s.to_string()),
            payload: b"x".to_vec(),
            delivery_state: "pending".to_string(),
            delivery_attempts: 0,
            created_at: UniversalTimestamp::now(),
            delivered_at: None,
            acked_at: None,
        }
    }

    #[tokio::test]
    async fn deliver_to_unregistered_recipient_is_no_route() {
        let sink = WsDeliverySink::new();
        let outcome = sink.deliver(&row("agent:1", Some("t1"))).await.unwrap();
        assert_eq!(outcome, DeliveryOutcome::NoRoute);
    }

    #[tokio::test]
    async fn deliver_to_registered_recipient_pushes_frame() {
        let sink = WsDeliverySink::new();
        let (_, mut rx) = sink.register("agent:1", Some("t1"));
        let outcome = sink.deliver(&row("agent:1", Some("t1"))).await.unwrap();
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        let msg = rx.recv().await.expect("frame should arrive");
        match msg {
            ServerMessage::Push {
                id,
                recipient,
                tenant_id,
                ..
            } => {
                assert_eq!(id, 1);
                assert_eq!(recipient, "agent:1");
                assert_eq!(tenant_id.as_deref(), Some("t1"));
            }
            other => panic!("expected Push, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn tenant_isolation_recipient_string_alone_is_not_enough() {
        let sink = WsDeliverySink::new();
        // Same recipient name in two different tenants → distinct keys.
        let (t1_id, mut t1) = sink.register("agent:1", Some("t1"));
        let _t2 = sink.register("agent:1", Some("t2"));

        let outcome = sink.deliver(&row("agent:1", Some("t1"))).await.unwrap();
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        // t1 received it; t2 must not.
        let _ = t1.recv().await.expect("t1 receives");
        // No way to assert t2 didn't, except by deregistering t1 and re-checking:
        sink.unregister("agent:1", Some("t1"), t1_id);
        let outcome2 = sink.deliver(&row("agent:1", Some("t1"))).await.unwrap();
        assert_eq!(outcome2, DeliveryOutcome::NoRoute);
    }

    #[tokio::test]
    async fn full_channel_returns_no_route_for_backpressure() {
        let sink = WsDeliverySink::new();
        let (_, _rx) = sink.register("agent:1", None);
        // Saturate the channel (depth=32) without draining.
        for _ in 0..CHANNEL_DEPTH {
            let outcome = sink.deliver(&row("agent:1", None)).await.unwrap();
            assert_eq!(outcome, DeliveryOutcome::Delivered);
        }
        // Next send must report NoRoute (relay leaves the row pending for retry).
        let outcome = sink.deliver(&row("agent:1", None)).await.unwrap();
        assert_eq!(outcome, DeliveryOutcome::NoRoute);
    }

    fn ops_frame() -> ServerMessage {
        ServerMessage::push(
            0,
            "ops_metrics",
            "ops_metrics:global",
            Some("t1".to_string()),
            b"{}",
        )
    }

    // CLOACINA-T-0952: two tabs on one tenant both get the ops metrics.
    #[tokio::test]
    async fn broadcast_recipient_keeps_every_subscriber() {
        let sink = WsDeliverySink::new();
        let (_, mut a) = sink.register("ops_metrics:global", Some("t1"));
        let (_, mut b) = sink.register("ops_metrics:global", Some("t1"));
        assert_eq!(sink.len(), 2);

        assert!(sink.push_direct("ops_metrics:global", Some("t1"), ops_frame()));
        assert_eq!(a.recv().await, Some(ops_frame()));
        assert_eq!(b.recv().await, Some(ops_frame()));
    }

    // CLOACINA-T-0952: one subscriber leaving does not cut off the other.
    #[tokio::test]
    async fn broadcast_unregister_removes_only_that_connection() {
        let sink = WsDeliverySink::new();
        let (a_id, a) = sink.register("ops_metrics:global", Some("t1"));
        let (_, mut b) = sink.register("ops_metrics:global", Some("t1"));
        drop(a);
        sink.unregister("ops_metrics:global", Some("t1"), a_id);

        assert!(sink.has_recipient("ops_metrics:global", Some("t1")));
        assert!(sink.push_direct("ops_metrics:global", Some("t1"), ops_frame()));
        assert_eq!(b.recv().await, Some(ops_frame()));
    }

    // CLOACINA-T-0952: a closed subscriber is pruned and the rest still receive.
    #[tokio::test]
    async fn broadcast_push_prunes_closed_subscriber() {
        let sink = WsDeliverySink::new();
        let (_, a) = sink.register("ops_metrics:global", Some("t1"));
        let (_, mut b) = sink.register("ops_metrics:global", Some("t1"));
        drop(a);

        assert!(sink.push_direct("ops_metrics:global", Some("t1"), ops_frame()));
        assert_eq!(b.recv().await, Some(ops_frame()));
        assert_eq!(sink.len(), 1);
    }

    // CLOACINA-T-1051: two followers of one execution in one tenant both get
    // each event; the second does not cut off the first.
    #[tokio::test]
    async fn execution_events_go_to_every_follower_of_the_tenant() {
        let sink = WsDeliverySink::new();
        let (first_id, mut first) = sink.register("exec_events:e1", Some("t1"));
        let (_, mut second) = sink.register("exec_events:e1", Some("t1"));
        // A follower with the same id in another tenant is another key.
        let (_, mut other_tenant) = sink.register("exec_events:e1", Some("t2"));
        assert_eq!(sink.len(), 3);

        let outcome = sink
            .deliver(&row("exec_events:e1", Some("t1")))
            .await
            .unwrap();
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        assert!(
            first.try_recv().is_ok(),
            "the first follower is not cut off"
        );
        assert!(second.try_recv().is_ok());
        assert!(
            other_tenant.try_recv().is_err(),
            "another tenant gets nothing"
        );

        // One follower leaves: the other still gets the events.
        drop(first);
        sink.unregister("exec_events:e1", Some("t1"), first_id);
        let outcome = sink
            .deliver(&row("exec_events:e1", Some("t1")))
            .await
            .unwrap();
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        assert!(second.try_recv().is_ok());
    }

    // A follower that went away without unregistering is pruned; with no
    // follower left the row stays pending.
    #[tokio::test]
    async fn execution_events_with_no_live_follower_are_no_route() {
        let sink = WsDeliverySink::new();
        let (_, gone) = sink.register("exec_events:e1", Some("t1"));
        drop(gone);
        let outcome = sink
            .deliver(&row("exec_events:e1", Some("t1")))
            .await
            .unwrap();
        assert_eq!(outcome, DeliveryOutcome::NoRoute);
        assert_eq!(sink.len(), 0);
    }

    // The queue stays single-consumer: a new connection replaces the old one.
    #[tokio::test]
    async fn single_consumer_recipient_is_replaced() {
        let sink = WsDeliverySink::new();
        let (_, mut old) = sink.register("agent:1", Some("t1"));
        let (_, mut new) = sink.register("agent:1", Some("t1"));
        assert_eq!(sink.len(), 1);
        assert_eq!(old.recv().await, None, "old handler unwinds");

        let outcome = sink.deliver(&row("agent:1", Some("t1"))).await.unwrap();
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        assert!(new.recv().await.is_some());
    }

    // CLOACINA-T-0952: the replaced handler's unregister on its way out must
    // not remove the connection that replaced it.
    #[tokio::test]
    async fn replaced_handler_unregister_keeps_the_new_connection() {
        let sink = WsDeliverySink::new();
        let (old_id, _old) = sink.register("agent:1", Some("t1"));
        let (_, mut new) = sink.register("agent:1", Some("t1"));
        sink.unregister("agent:1", Some("t1"), old_id);

        assert!(sink.has_recipient("agent:1", Some("t1")));
        let outcome = sink.deliver(&row("agent:1", Some("t1"))).await.unwrap();
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        assert!(new.recv().await.is_some());
    }
}
