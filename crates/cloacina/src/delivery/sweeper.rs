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

//! The safety net sweeper of the delivery substrate
//! (COLLIERY-I-0114 / CLOACINA-D-0012 / CLOACINA-A-0006, task CLOACINA-T-0628).
//!
//! The sweeper **makes the delivery of the substrate at-least-once.** The relay
//! (CLOACINA-T-0626) drains and pushes at each wake. The WebSocket handler (CLOACINA-T-0627) sets
//! the `delivered` rows of a recipient back to `pending` when it connects again.
//!
//! But some rows can stay open with no delivery. One cause is a recipient that
//! does not connect again. Other causes are a `NOTIFY` lost during a new `LISTEN`
//! connection, and a replica that crashed between the commit and the ack. At each interval, the
//! sweeper finds the rows that are open past a threshold and sends them back
//! through the relay.
//!
//! ## Many replicas (OQ-D)
//!
//! Each replica can run a sweeper. The sweepers need **no** owner, because
//! [`crate::dal::unified::delivery_outbox::DeliveryOutboxDAL::reset_to_pending`]
//! is an atomic compare-and-set. When N sweepers reset the same row at the same
//! time, one gets `Ok(())` and N-1 get `InvalidStateTransition`. The sweeper
//! ignores that error. Thus the substrate of version 1 needs no claim column
//! for each replica and no elected sweeper.
//!
//! ## Cost (NFR-1.2.1)
//!
//! One sweep costs `O(stuck rows + 1 count query)` at each `sweep_interval`
//! (default 30s). The relay does the normal delivery after `NOTIFY` wakes, so
//! the sweeper is only a safety net. Its traffic is very small compared to the
//! old "anything ready?" poll loops.

use std::time::Duration;

use tokio::sync::watch;
use tracing::{debug, warn};

use crate::dal::DAL;
use crate::database::universal_types::UniversalTimestamp;
use crate::delivery::WakeHandle;
use crate::error::ValidationError;
use crate::models::delivery_outbox::DeliveryState;

/// The settings of the sweeper.
#[derive(Debug, Clone)]
pub struct SweeperConfig {
    /// The time between two scans.
    pub sweep_interval: Duration,
    /// The age at which the sweeper takes a row again. It takes a `pending` row
    /// when its `created_at` is before `now - stuck_threshold`. It takes a
    /// `delivered` row when its `delivered_at` (its last delivery or lease
    /// renewal) is before that time.
    pub stuck_threshold: Duration,
    /// The maximum number of rows that one sweep reads. It sets a limit on the
    /// work of one tick.
    pub batch_limit: i64,
}

impl Default for SweeperConfig {
    fn default() -> Self {
        Self {
            sweep_interval: Duration::from_secs(30),
            stuck_threshold: Duration::from_secs(60),
            batch_limit: 256,
        }
    }
}

/// The periodic safety net scan of the delivery outbox.
pub struct DeliverySweeper {
    dal: DAL,
    wake: WakeHandle,
    config: SweeperConfig,
}

impl DeliverySweeper {
    /// Makes a sweeper with [`SweeperConfig::default`].
    pub fn new(dal: DAL, wake: WakeHandle) -> Self {
        Self::with_config(dal, wake, SweeperConfig::default())
    }

    /// Makes a sweeper with `config`.
    pub fn with_config(dal: DAL, wake: WakeHandle, config: SweeperConfig) -> Self {
        Self { dal, wake, config }
    }

    /// Runs until `shutdown` changes to `true`, or until the sender drops.
    /// The first scan occurs after one `sweep_interval`.
    // Cognitive complexity 30 (limit 25), 9 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut ticker = tokio::time::interval(self.config.sweep_interval);
        // The first tick fires immediately; we want to wait one interval so
        // startup doesn't race the relay's own catch-up drain.
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    match self.sweep_once().await {
                        Ok(reset) => debug!(reset, "delivery sweep complete"),
                        Err(e) => warn!(error = %e, "delivery sweep failed"),
                    }
                }
                res = shutdown.changed() => {
                    if res.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
        debug!("delivery sweeper stopped");
    }

    /// Does one sweep. Returns the number of rows that it sets back from
    /// `delivered` to `pending`. It does not change a stuck `pending` row.
    /// Instead, a wake at the end of the sweep makes the relay drain it again.
    ///
    /// # Errors
    /// Returns a `ValidationError` when the read of the stuck rows fails. A failed reset of one
    /// row does not return an error.
    pub async fn sweep_once(&self) -> Result<usize, ValidationError> {
        let cutoff_chrono = chrono::Utc::now()
            - chrono::Duration::from_std(self.config.stuck_threshold)
                .unwrap_or_else(|_| chrono::Duration::seconds(60));
        let cutoff = UniversalTimestamp(cutoff_chrono);

        let stuck = self
            .dal
            .delivery_outbox()
            .list_stuck(cutoff, self.config.batch_limit)
            .await?;

        let mut reset = 0usize;
        for row in &stuck {
            // Delivered-past-threshold rows = pushed but not acked. Reset to
            // pending so the relay re-pushes (idempotent for the recipient per
            // the envelope contract). Pending-past-threshold rows are left as-is
            // — the wake below tells the relay to re-drain.
            if row.state() == Some(DeliveryState::Delivered) {
                // COLLIERY-I-0139: retry transient DB contention (sqlite
                // busy/locked) so it isn't misread as a CAS loss — under
                // concurrent sweepers a transient lock on BOTH meant NO ONE
                // reset the row. A genuine CAS loss (row left `delivered`
                // concurrently) is a different error shape and still skips.
                match crate::executor::result_handler::retry_transient(
                    5,
                    std::time::Duration::from_millis(50),
                    || async { self.dal.delivery_outbox().reset_to_pending(row.id).await },
                )
                .await
                {
                    Ok(()) => reset += 1,
                    // Race with another sweeper or with an ack: row already
                    // moved out of `delivered`. Safe to ignore.
                    Err(e) => debug!(
                        id = row.id,
                        error = %e,
                        "sweep reset skipped (state changed concurrently)"
                    ),
                }
            }
        }

        // One wake per non-empty sweep coalesces multiple redeliveries into a
        // single drain pass (relay's Notify holds at most one permit).
        if !stuck.is_empty() {
            self.wake.wake();
        }

        metrics::counter!("cloacina_delivery_outbox_sweep_runs_total").increment(1);
        if reset > 0 {
            metrics::counter!("cloacina_delivery_outbox_sweep_redeliveries_total")
                .increment(reset as u64);
        }
        match self.dal.delivery_outbox().count_open().await {
            Ok(n) => metrics::gauge!("cloacina_delivery_outbox_open").set(n as f64),
            Err(e) => debug!(error = %e, "count_open failed during sweep"),
        }

        Ok(reset)
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::database::Database;
    use crate::delivery::{DeliveryOutcome, DeliveryRelay, DeliverySink};
    use crate::models::delivery_outbox::{DeliveryOutbox, NewDeliveryOutbox};
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};

    async fn unique_dal() -> DAL {
        let url = format!(
            "file:delivery_sweeper_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    fn work(recipient: &str) -> NewDeliveryOutbox {
        NewDeliveryOutbox {
            recipient: recipient.to_string(),
            kind: "work".to_string(),
            tenant_id: None,
            payload: b"x".to_vec(),
        }
    }

    /// A minimal sink, so that the test can make a real relay and a real wake
    /// handle for the sweeper. It drops all rows; the sweeper tests do not read it.
    struct NullSink;
    #[async_trait]
    impl DeliverySink for NullSink {
        async fn deliver(
            &self,
            _row: &DeliveryOutbox,
        ) -> Result<DeliveryOutcome, crate::delivery::DeliveryError> {
            Ok(DeliveryOutcome::NoRoute)
        }
    }

    fn make_sweeper(dal: DAL, threshold: Duration) -> DeliverySweeper {
        let relay = DeliveryRelay::new(dal.clone(), Arc::new(NullSink));
        let wake = relay.wake_handle();
        DeliverySweeper::with_config(
            dal,
            wake,
            SweeperConfig {
                sweep_interval: Duration::from_secs(30),
                stuck_threshold: threshold,
                batch_limit: 256,
            },
        )
    }

    #[tokio::test]
    async fn sweep_resets_stuck_delivered_rows() {
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(work("agent:1"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();

        // Threshold = 0 → "stuck" means "older than now", which the row is.
        let sweeper = make_sweeper(dal.clone(), Duration::ZERO);
        let reset = sweeper.sweep_once().await.unwrap();
        assert_eq!(reset, 1);

        // Row is back in pending; visible via the relay's drain query.
        let pending = dal.delivery_outbox().list_pending(10).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, row.id);
    }

    #[tokio::test]
    async fn sweep_skips_fresh_rows() {
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(work("agent:1"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();

        // 1-hour threshold → the just-enqueued row is not yet stuck.
        let sweeper = make_sweeper(dal.clone(), Duration::from_secs(3600));
        let reset = sweeper.sweep_once().await.unwrap();
        assert_eq!(reset, 0, "fresh row should not be considered stuck");

        // State unchanged.
        let open = dal
            .delivery_outbox()
            .list_open_for_recipient("agent:1", 10)
            .await
            .unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].delivery_state, "delivered");
    }

    #[tokio::test]
    async fn second_sweep_is_idempotent() {
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(work("agent:1"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();

        let sweeper = make_sweeper(dal.clone(), Duration::ZERO);
        assert_eq!(sweeper.sweep_once().await.unwrap(), 1);
        // Row is now pending → second sweep finds it in `list_stuck` (still
        // open + past cutoff) but skips it (not in delivered state). Reset = 0.
        assert_eq!(sweeper.sweep_once().await.unwrap(), 0);

        // Still exactly one pending row, no duplicates created.
        assert_eq!(
            dal.delivery_outbox().list_pending(10).await.unwrap().len(),
            1
        );
    }

    /// Two sweepers reset the same stuck row at the same time. One wins the
    /// reset compare-and-set at most. Neither gives an error to the caller;
    /// each reports 0 or 1.
    #[tokio::test]
    async fn concurrent_sweepers_are_race_safe() {
        let dal = unique_dal().await;
        let _r = dal
            .delivery_outbox()
            .enqueue(work("agent:1"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(_r.id).await.unwrap();

        let a = make_sweeper(dal.clone(), Duration::ZERO);
        let b = make_sweeper(dal.clone(), Duration::ZERO);

        let (ra, rb) = tokio::join!(a.sweep_once(), b.sweep_once());
        let total = ra.unwrap() + rb.unwrap();
        assert_eq!(total, 1, "exactly one sweeper should win the reset CAS");

        // Either way the row ends up in pending exactly once.
        assert_eq!(
            dal.delivery_outbox().list_pending(10).await.unwrap().len(),
            1
        );

        // Sanity: the per-sweep metric counter doesn't need verification here;
        // metrics-format tests cover registration.
        let _ = Mutex::new(()); // suppress unused-import warning for Mutex
    }
}
