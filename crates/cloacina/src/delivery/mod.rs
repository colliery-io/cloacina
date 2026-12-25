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

//! The delivery relay of the substrate for messages between services
//! (spec CLOACINA-D-0012, ADR CLOACINA-A-0006, task CLOACINA-T-0626).
//!
//! The relay changes the durable `dal::unified::delivery_outbox` into a
//! push that events start. When a wake comes, the relay reads the `pending`
//! rows and gives each row to a [`DeliverySink`]. Then it marks the delivered
//! rows. Two wake sources feed the relay:
//!
//! - **In the process** ([`WakeHandle`]): the producer wakes the relay of its own
//!   replica after the enqueue. No database round trip occurs.
//! - **Across replicas** (`LISTEN`/`NOTIFY`, PostgreSQL): `run_pg_listener`
//!   listens on a channel with a `tokio-postgres` connection. It sends each
//!   notification to a [`WakeHandle`]. The `delivery_outbox_notify` trigger
//!   sends the `NOTIFY`.
//!
//! The relay does **no polling** in normal operation: it waits for its wake
//! signal. The sweeper (`sweeper`, CLOACINA-T-0628) is the only periodic scan. It is a
//! safety net for a lost `NOTIFY` or a crash, not the delivery path.
//!
//! The server runs the relay on PostgreSQL only. The drain loop works on both
//! backends, so the unit tests run it on SQLite.
//!
//! The sweeper, `run_pg_listener`, `CompositeDeliverySink` and
//! `envelope::push_from_row` build only with the feature `server-internal`
//! (CLOACINA-T-1449).

pub mod envelope;
#[cfg(all(feature = "postgres", feature = "server-internal"))]
mod pg_tls;
#[cfg(feature = "server-internal")]
pub mod sweeper;
pub use envelope::{
    ClientMessage, DELIVERY_PROTOCOL_VERSION, EnvelopeError, ReactorFiring, ServerMessage,
};
#[cfg(feature = "server-internal")]
pub use sweeper::{DeliverySweeper, SweeperConfig};

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::{Notify, watch};
use tracing::{debug, error, warn};

use crate::dal::DAL;
use crate::models::delivery_outbox::DeliveryOutbox;

/// The default number of rows that one wake drains before the relay waits again.
const DEFAULT_DRAIN_BATCH: i64 = 256;

/// The errors that a [`DeliverySink`] can give. The contract makes them
/// transient: a failed delivery keeps the row `pending` for the next wake or
/// the sweeper.
#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// The sink could not deliver the row. The value is the error text.
    #[error("sink delivery failed: {0}")]
    Sink(String),
}

/// The result when the relay gives a row to a sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryOutcome {
    /// The sink pushed the row to the recipient. The relay marks the row `delivered`.
    Delivered,
    /// This replica cannot reach the recipient now, because it does not own a
    /// connection to it. The row stays `pending`. The relay of a different
    /// replica (after a `NOTIFY`) or the sweeper delivers it. Thus the owner of
    /// the connection gets the row, and the relay needs no roster.
    NoRoute,
}

/// The transport that delivers an outbox row to the recipient that the row names.
///
/// The server has a WebSocket sink (CLOACINA-T-0627) that pushes the row in the
/// substrate envelope. The engine has a sink for the accumulators of reactors
/// (CLOACINA-T-0851). `CompositeDeliverySink` joins sinks.
#[async_trait]
pub trait DeliverySink: Send + Sync {
    /// Gives one outbox row to the recipient that it names, and says if it delivered it.
    async fn deliver(&self, row: &DeliveryOutbox) -> Result<DeliveryOutcome, DeliveryError>;
}

/// Gives one outbox row to each sink in turn, until one sink delivers it.
///
/// The relay takes one sink, but a replica has more than one kind of recipient.
/// These are WebSocket subscribers and (CLOACINA-T-0851) events for the
/// accumulators that this replica owns.
///
/// This is safe because [`DeliveryOutcome::NoRoute`] means "not mine now", not
/// "failure". Each sink gets rows of other subsystems and declines them. Thus
/// the composite needs no table of recipient prefixes. Such a table would hold
/// address rules in a second place, and it could become different from the sinks.
///
/// When no sink delivers the row, the composite gives the first error. With no
/// error, it gives [`DeliveryOutcome::NoRoute`].
#[cfg(feature = "server-internal")]
pub struct CompositeDeliverySink {
    sinks: Vec<Arc<dyn DeliverySink>>,
}

#[cfg(feature = "server-internal")]
impl CompositeDeliverySink {
    /// Makes a composite of `sinks`, which it tries in this order.
    pub fn new(sinks: Vec<Arc<dyn DeliverySink>>) -> Self {
        Self { sinks }
    }
}

#[cfg(feature = "server-internal")]
#[async_trait]
impl DeliverySink for CompositeDeliverySink {
    async fn deliver(&self, row: &DeliveryOutbox) -> Result<DeliveryOutcome, DeliveryError> {
        // Hold the first error but keep trying: a sink that failed says nothing
        // about whether a later one owns this recipient. Reporting the error
        // immediately would leave a deliverable row pending behind an unrelated
        // subsystem's transient fault.
        let mut first_error: Option<DeliveryError> = None;
        for sink in &self.sinks {
            match sink.deliver(row).await {
                Ok(DeliveryOutcome::Delivered) => return Ok(DeliveryOutcome::Delivered),
                Ok(DeliveryOutcome::NoRoute) => continue,
                Err(e) => {
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                }
            }
        }
        // Nobody delivered. Surface an error if one occurred, so a real fault is
        // not silently indistinguishable from "no replica owns this yet".
        match first_error {
            Some(e) => Err(e),
            None => Ok(DeliveryOutcome::NoRoute),
        }
    }
}

/// A handle that producers (and the `LISTEN` task) use to wake the relay. You can clone it.
#[derive(Clone)]
pub struct WakeHandle {
    notify: Arc<Notify>,
}

impl Default for WakeHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl WakeHandle {
    /// A wake handle that belongs to no relay (CLOACINA-T-1015). A loop other
    /// than the relay waits on it with [`notified`](Self::notified). The loop
    /// gives a clone to `run_pg_listener` for its own channel.
    pub fn new() -> Self {
        Self {
            notify: Arc::new(Notify::new()),
        }
    }

    /// Waits for the next [`wake`](Self::wake). When a wake comes and nothing
    /// waits, the handle keeps it as one permit.
    pub async fn notified(&self) {
        self.notify.notified().await;
    }

    /// Wakes the relay to drain. Many wakes between two drains give one drain,
    /// which reads all pending rows. When a wake comes and nothing waits, the
    /// handle keeps it as one permit. Thus the relay does not lose a wake at the
    /// end of a drain.
    pub fn wake(&self) {
        self.notify.notify_one();
    }
}

/// Drains the delivery outbox on demand and pushes rows to a [`DeliverySink`].
pub struct DeliveryRelay {
    dal: DAL,
    sink: Arc<dyn DeliverySink>,
    notify: Arc<Notify>,
    drain_batch: i64,
}

impl DeliveryRelay {
    /// Creates a relay over the given DAL and sink.
    pub fn new(dal: DAL, sink: Arc<dyn DeliverySink>) -> Self {
        Self {
            dal,
            sink,
            notify: Arc::new(Notify::new()),
            drain_batch: DEFAULT_DRAIN_BATCH,
        }
    }

    /// Returns a wake handle for producers and for the `LISTEN` task.
    pub fn wake_handle(&self) -> WakeHandle {
        WakeHandle {
            notify: self.notify.clone(),
        }
    }

    /// Drains one batch of `pending` rows. It gives each row to the sink and marks
    /// the delivered rows. A row that the sink cannot route, or that gives an
    /// error, stays `pending`. Returns the number of rows marked `delivered`.
    ///
    /// # Errors
    /// Returns a `ValidationError` when the read of the pending rows fails.
    /// A failed delivery or mark of one row does not return an error: it logs it.
    // Cognitive complexity 35 (limit 25), 7 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub async fn drain_once(&self) -> Result<usize, crate::error::ValidationError> {
        let rows = self
            .dal
            .delivery_outbox()
            .list_pending(self.drain_batch)
            .await?;

        let mut delivered = 0usize;
        for row in rows {
            match self.sink.deliver(&row).await {
                Ok(DeliveryOutcome::Delivered) => {
                    match self.dal.delivery_outbox().mark_delivered(row.id).await {
                        Ok(()) => delivered += 1,
                        Err(crate::error::ValidationError::InvalidStateTransition { .. }) => {
                            // Benign race: the recipient acked the row (now
                            // `acked`), a sweeper reset it, or another replica
                            // handled it between our drain read and this CAS.
                            // Either way the row has already advanced; nothing
                            // to do here.
                            debug!(id = row.id, "mark_delivered skipped — row already advanced");
                        }
                        Err(e) => warn!(
                            id = row.id,
                            error = %e,
                            "delivery_outbox: mark_delivered failed; row stays pending for retry"
                        ),
                    }
                }
                Ok(DeliveryOutcome::NoRoute) => debug!(
                    id = row.id,
                    recipient = %row.recipient,
                    "delivery_outbox: no local route; leaving pending"
                ),
                Err(e) => warn!(
                    id = row.id,
                    error = %e,
                    "delivery_outbox: sink delivery failed; leaving pending"
                ),
            }
        }
        Ok(delivered)
    }

    /// Runs the relay until `shutdown` changes to `true`. It drains once at the
    /// start, for the rows that came before the relay listened. Then it drains
    /// at each wake. It has no periodic timer: only events start a drain.
    // Cognitive complexity 31 (limit 25), 10 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        if let Err(e) = self.drain_once().await {
            error!(error = %e, "delivery_outbox: initial catch-up drain failed");
        }
        loop {
            tokio::select! {
                _ = self.notify.notified() => {
                    if let Err(e) = self.drain_once().await {
                        error!(error = %e, "delivery_outbox: drain failed");
                    }
                }
                res = shutdown.changed() => {
                    // Sender dropped or shutdown requested.
                    if res.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
        debug!("delivery_outbox: relay shut down");
    }
}

/// Runs a PostgreSQL `LISTEN` loop on `channel`, and wakes `wake` at each
/// notification. This is the wake across replicas of [[CLOACINA-A-0006]]. The loop
/// also wakes once after each connect, for the rows that came while it had no
/// connection. It connects again after a fixed backoff until `shutdown` changes
/// to `true`.
///
/// `conn_str` is a libpq URL from the server configuration, because `Database`
/// does not keep it. The connection takes TLS from the `sslmode` of the URL,
/// with the same rule as the main pool (CLOACINA-T-1481, `pg_tls`).
#[cfg(all(feature = "postgres", feature = "server-internal"))]
pub async fn run_pg_listener(
    conn_str: String,
    channel: String,
    wake: WakeHandle,
    mut shutdown: watch::Receiver<bool>,
) {
    use std::time::Duration;
    const BACKOFF: Duration = Duration::from_secs(1);

    loop {
        if *shutdown.borrow() {
            break;
        }
        match listen_once(&conn_str, &channel, &wake, &mut shutdown).await {
            Ok(()) => break, // clean shutdown
            Err(e) => {
                warn!(error = %e, channel = %channel, "LISTEN connection lost; reconnecting after backoff");
                tokio::select! {
                    _ = tokio::time::sleep(BACKOFF) => {}
                    _ = shutdown.changed() => {}
                }
            }
        }
    }
    debug!(channel = %channel, "LISTEN loop stopped");
}

/// One `LISTEN` session. It returns `Ok(())` only at a shutdown. A lost
/// connection returns `Err`, so that the caller connects again.
#[cfg(all(feature = "postgres", feature = "server-internal"))]
async fn listen_once(
    conn_str: &str,
    channel: &str,
    wake: &WakeHandle,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(), DeliveryError> {
    let (client, driver, mut rx) = pg_tls::connect(conn_str)
        .await
        .map_err(|e| DeliveryError::Sink(format!("connect: {e}")))?;

    client
        .batch_execute(&format!("LISTEN {channel}"))
        .await
        .map_err(|e| DeliveryError::Sink(format!("LISTEN: {e}")))?;

    // Catch-up wake for anything enqueued before this session was listening.
    wake.wake();

    let outcome = loop {
        tokio::select! {
            maybe = rx.recv() => match maybe {
                Some(()) => wake.wake(),
                // Driver ended → connection dropped. Surface as error to reconnect.
                None => break Err(DeliveryError::Sink("LISTEN connection closed".to_string())),
            },
            res = shutdown.changed() => {
                // Either an explicit shutdown signal or the sender was dropped
                // (process exit). Both mean "stop the LISTEN cleanly".
                if res.is_err() || *shutdown.borrow() {
                    break Ok(());
                }
            }
        }
    };

    driver.abort();
    drop(client); // hold the client (and thus the LISTEN) until here
    outcome
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::database::Database;
    use crate::models::delivery_outbox::NewDeliveryOutbox;
    use std::sync::Mutex;
    use std::time::Duration;

    async fn unique_dal() -> DAL {
        let url = format!(
            "file:delivery_relay_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    /// A sink with a fixed answer, for composing.
    struct ScriptedSink(std::sync::Mutex<Option<Result<DeliveryOutcome, DeliveryError>>>);

    impl ScriptedSink {
        fn delivered() -> Arc<Self> {
            Arc::new(Self(Mutex::new(Some(Ok(DeliveryOutcome::Delivered)))))
        }
        fn no_route() -> Arc<Self> {
            Arc::new(Self(Mutex::new(Some(Ok(DeliveryOutcome::NoRoute)))))
        }
        fn failing() -> Arc<Self> {
            Arc::new(Self(Mutex::new(Some(Err(DeliveryError::Sink(
                "boom".into(),
            ))))))
        }
    }

    #[async_trait]
    impl DeliverySink for ScriptedSink {
        async fn deliver(&self, _row: &DeliveryOutbox) -> Result<DeliveryOutcome, DeliveryError> {
            match self.0.lock().unwrap().as_ref() {
                Some(Ok(o)) => Ok(*o),
                Some(Err(DeliveryError::Sink(m))) => Err(DeliveryError::Sink(m.clone())),
                None => Ok(DeliveryOutcome::NoRoute),
            }
        }
    }

    fn composite_row() -> DeliveryOutbox {
        DeliveryOutbox {
            id: 1,
            recipient: "accumulator:win".to_string(),
            kind: "reactor_event".to_string(),
            tenant_id: None,
            payload: b"x".to_vec(),
            delivery_state: "pending".to_string(),
            delivery_attempts: 0,
            created_at: crate::database::universal_types::UniversalTimestamp::now(),
            delivered_at: None,
            acked_at: None,
        }
    }

    #[tokio::test]
    async fn composite_delivers_via_the_sink_that_owns_the_recipient() {
        let c =
            CompositeDeliverySink::new(vec![ScriptedSink::no_route(), ScriptedSink::delivered()]);
        assert_eq!(
            c.deliver(&composite_row()).await.unwrap(),
            DeliveryOutcome::Delivered
        );
    }

    #[tokio::test]
    async fn composite_reports_no_route_when_nobody_owns_it() {
        let c =
            CompositeDeliverySink::new(vec![ScriptedSink::no_route(), ScriptedSink::no_route()]);
        assert_eq!(
            c.deliver(&composite_row()).await.unwrap(),
            DeliveryOutcome::NoRoute
        );
    }

    /// A transient fault of one sink must not hide a different sink that CAN
    /// deliver. Otherwise, a short fault of an unrelated subsystem keeps a row
    /// that a sink can deliver in `pending`.
    #[tokio::test]
    async fn composite_keeps_trying_after_a_sink_errors() {
        let c =
            CompositeDeliverySink::new(vec![ScriptedSink::failing(), ScriptedSink::delivered()]);
        assert_eq!(
            c.deliver(&composite_row()).await.unwrap(),
            DeliveryOutcome::Delivered
        );
    }

    /// When no sink delivers, a real fault must still show. Otherwise, it looks
    /// the same as "no replica owns this yet", and nobody sees it.
    #[tokio::test]
    async fn composite_surfaces_an_error_when_nothing_delivered() {
        let c = CompositeDeliverySink::new(vec![ScriptedSink::failing(), ScriptedSink::no_route()]);
        assert!(c.deliver(&composite_row()).await.is_err());
    }

    fn work(recipient: &str) -> NewDeliveryOutbox {
        NewDeliveryOutbox {
            recipient: recipient.to_string(),
            kind: "work".to_string(),
            tenant_id: None,
            payload: b"payload".to_vec(),
        }
    }

    /// A sink that records the ids of the rows it gets, with an outcome that
    /// the test sets.
    struct CollectingSink {
        seen: Mutex<Vec<i64>>,
        outcome: DeliveryOutcome,
    }

    impl CollectingSink {
        fn new(outcome: DeliveryOutcome) -> Arc<Self> {
            Arc::new(Self {
                seen: Mutex::new(Vec::new()),
                outcome,
            })
        }
        fn seen(&self) -> Vec<i64> {
            self.seen.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl DeliverySink for CollectingSink {
        async fn deliver(&self, row: &DeliveryOutbox) -> Result<DeliveryOutcome, DeliveryError> {
            self.seen.lock().unwrap().push(row.id);
            Ok(self.outcome)
        }
    }

    #[tokio::test]
    async fn test_drain_delivers_pending_and_marks_delivered() {
        let dal = unique_dal().await;
        let r1 = dal
            .delivery_outbox()
            .enqueue(work("agent:1"))
            .await
            .unwrap();

        let sink = CollectingSink::new(DeliveryOutcome::Delivered);
        let relay = DeliveryRelay::new(dal.clone(), sink.clone());

        let delivered = relay.drain_once().await.unwrap();
        assert_eq!(delivered, 1);
        assert_eq!(sink.seen(), vec![r1.id]);
        // Delivered rows leave the pending set, so a second drain is a no-op.
        assert_eq!(relay.drain_once().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn test_no_route_leaves_row_pending() {
        let dal = unique_dal().await;
        dal.delivery_outbox()
            .enqueue(work("agent:1"))
            .await
            .unwrap();

        let sink = CollectingSink::new(DeliveryOutcome::NoRoute);
        let relay = DeliveryRelay::new(dal.clone(), sink.clone());

        assert_eq!(relay.drain_once().await.unwrap(), 0);
        // Row was offered to the sink but stays pending for another replica.
        assert_eq!(sink.seen().len(), 1);
        assert_eq!(
            dal.delivery_outbox().list_pending(10).await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn test_in_process_wake_triggers_drain() {
        let dal = unique_dal().await;
        let sink = CollectingSink::new(DeliveryOutcome::Delivered);
        let relay = DeliveryRelay::new(dal.clone(), sink.clone());
        let wake = relay.wake_handle();

        let (tx, rx) = watch::channel(false);
        let handle = tokio::spawn(relay.run(rx));

        // Enqueue after the relay is running, then wake it.
        let r = dal
            .delivery_outbox()
            .enqueue(work("agent:1"))
            .await
            .unwrap();
        wake.wake();

        // The drain is async; wait briefly for the row to be delivered.
        let mut got = false;
        for _ in 0..50 {
            if sink.seen().contains(&r.id) {
                got = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(got, "wake did not trigger delivery");

        tx.send(true).unwrap();
        let _ = handle.await;
    }
}
