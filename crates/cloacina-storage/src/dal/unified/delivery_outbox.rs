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

//! Unified Delivery Outbox DAL (substrate — CLOACINA-D-0012 / CLOACINA-A-0006, task CLOACINA-T-0625).
//!
//! The delivery outbox is the **durable system of record** for the interservice
//! communication substrate. A producer enqueues a row, if possible in the
//! transaction of the state change that made it. The relay pushes the row to
//! its recipient over WebSocket, and the recipient acks it. State machine:
//! `pending → delivered → acked`. The redelivery path is `delivered → pending`
//! (sweeper reclaim, reconnect resync).
//!
//! This table is not the old `task_outbox`. That table was a transient claim
//! queue from the scheduler to the executor, with competing consumers.
//! CLOACINA-T-0914 removed it. Each row here has a recipient, and the table
//! keeps the row until the ack.
//!
//! Each state transition is an **atomic compare-and-set** update. The update
//! filters on the expected current state. When it changes zero rows, the row
//! was in another state, and the result is
//! [`ValidationError::InvalidStateTransition`]. At runtime, only the server uses
//! the substrate, on PostgreSQL. The SQLite arms keep the unified schema the
//! same on both backends, and the tests use them.

use super::DAL;
use super::models::{NewUnifiedDeliveryOutbox, UnifiedDeliveryOutbox};
use crate::database::schema::unified::delivery_outbox;
use crate::database::universal_types::{UniversalBinary, UniversalTimestamp};
use crate::error::ValidationError;
use crate::models::delivery_outbox::{DeliveryOutbox, NewDeliveryOutbox};
use diesel::prelude::*;

const STATE_PENDING: &str = "pending";
const STATE_DELIVERED: &str = "delivered";
#[cfg(feature = "server-internal")]
const STATE_ACKED: &str = "acked";

/// Data access layer for delivery-outbox operations with runtime backend selection.
#[derive(Clone)]
pub struct DeliveryOutboxDAL<'a> {
    dal: &'a DAL,
}

fn to_domain(r: UnifiedDeliveryOutbox) -> DeliveryOutbox {
    DeliveryOutbox {
        id: r.id,
        recipient: r.recipient,
        kind: r.kind,
        tenant_id: r.tenant_id,
        payload: r.payload.into_inner(),
        delivery_state: r.delivery_state,
        delivery_attempts: r.delivery_attempts,
        created_at: r.created_at,
        delivered_at: r.delivered_at,
        acked_at: r.acked_at,
    }
}

impl<'a> DeliveryOutboxDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    // ── enqueue ────────────────────────────────────────────────────

    /// Enqueues a new outbox row in the `pending` state.
    ///
    /// For the atomicity guarantee (REQ-1.1.1), a producer makes the same insert
    /// in its own transaction. This method opens its own connection. Callers
    /// use it outside a transaction, and the tests use it.
    pub async fn enqueue(&self, new: NewDeliveryOutbox) -> Result<DeliveryOutbox, ValidationError> {
        let row = build_insert(new);
        let result: UnifiedDeliveryOutbox = crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(delivery_outbox::table)
                .values(&row)
                .get_result(conn)
        })?;
        Ok(to_domain(result))
    }

    // ── state transitions (atomic compare-and-set) ─────────────────

    /// `pending → delivered`: record that the relay pushed the row to its recipient.
    /// Increments `delivery_attempts` and stamps `delivered_at`.
    pub async fn mark_delivered(&self, id: i64) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        let affected = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                delivery_outbox::table
                    .filter(delivery_outbox::id.eq(id))
                    .filter(delivery_outbox::delivery_state.eq(STATE_PENDING)),
            )
            .set((
                delivery_outbox::delivery_state.eq(STATE_DELIVERED),
                delivery_outbox::delivered_at.eq(Some(now)),
                delivery_outbox::delivery_attempts.eq(delivery_outbox::delivery_attempts + 1),
            ))
            .execute(conn)
        })
        .map_err(ValidationError::from)?;
        transition_result(id, STATE_PENDING, STATE_DELIVERED, affected)
    }

    #[cfg(feature = "server-internal")]
    /// `pending|delivered → acked`: recipient confirmed receipt.
    ///
    /// Accepts BOTH `pending` and `delivered` as source states, because the
    /// relay and the recipient race. On localhost, the recipient can process a
    /// push frame and ack it before the `mark_delivered` CAS of the relay
    /// lands. The `try_send` of the sink returns before the UPDATE of the relay
    /// runs. With only `delivered → acked`, such a race drops the ack without
    /// a sign. The row then stays in `delivered` until the sweeper reclaims it.
    /// Both source states have the same meaning: the recipient saw the row.
    pub async fn mark_acked(&self, id: i64) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        let affected = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                delivery_outbox::table
                    .filter(delivery_outbox::id.eq(id))
                    .filter(delivery_outbox::delivery_state.ne(STATE_ACKED)),
            )
            .set((
                delivery_outbox::delivery_state.eq(STATE_ACKED),
                delivery_outbox::acked_at.eq(Some(now)),
            ))
            .execute(conn)
        })
        .map_err(ValidationError::from)?;
        transition_result(id, "pending|delivered", STATE_ACKED, affected)
    }

    #[cfg(feature = "server-internal")]
    /// Move every open row of `kind` and `tenant_id` from `from_recipient`
    /// to `to_recipient`, back to `pending` (CLOACINA-T-1320). The events of
    /// one reactor have a kind of their own. Thus this function moves them,
    /// and nothing else, to the new owner of the reactor. The rows keep their
    /// ids, so they keep their order. Returns how many rows moved.
    pub async fn reassign_open_rows_of_kind(
        &self,
        from_recipient: &str,
        to_recipient: &str,
        kind: &str,
        tenant_id: Option<&str>,
    ) -> Result<usize, ValidationError> {
        let (from, to, kind) = (
            from_recipient.to_string(),
            to_recipient.to_string(),
            kind.to_string(),
        );
        let tenant_id = tenant_id.map(str::to_string);
        let moved: usize = crate::interact_on_backend!(self.dal, |conn| {
            let base = delivery_outbox::table
                .filter(delivery_outbox::recipient.eq(&from))
                .filter(delivery_outbox::kind.eq(&kind))
                .filter(delivery_outbox::delivery_state.ne(STATE_ACKED));
            let set = (
                delivery_outbox::recipient.eq(&to),
                delivery_outbox::delivery_state.eq(STATE_PENDING),
                delivery_outbox::delivered_at.eq(None::<UniversalTimestamp>),
            );
            match &tenant_id {
                Some(t) => diesel::update(base.filter(delivery_outbox::tenant_id.eq(t)))
                    .set(set)
                    .execute(conn),
                None => diesel::update(base.filter(delivery_outbox::tenant_id.is_null()))
                    .set(set)
                    .execute(conn),
            }
        })
        .map_err(ValidationError::from)?;
        Ok(moved)
    }

    #[cfg(feature = "server-internal")]
    /// Address one open row to `to_recipient`, back to `pending`
    /// (CLOACINA-T-1320): an event that reached an agent that is not the
    /// owner of its reactor. Returns whether the row moved.
    pub async fn readdress_open_row(
        &self,
        id: i64,
        to_recipient: &str,
    ) -> Result<bool, ValidationError> {
        let to = to_recipient.to_string();
        let moved: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                delivery_outbox::table
                    .filter(delivery_outbox::id.eq(id))
                    .filter(delivery_outbox::delivery_state.ne(STATE_ACKED)),
            )
            .set((
                delivery_outbox::recipient.eq(&to),
                delivery_outbox::delivery_state.eq(STATE_PENDING),
                delivery_outbox::delivered_at.eq(None::<UniversalTimestamp>),
            ))
            .execute(conn)
        })
        .map_err(ValidationError::from)?;
        Ok(moved == 1)
    }

    #[cfg(feature = "server-internal")]
    /// Close every open row of `kind` for `recipient` (CLOACINA-T-1317):
    /// `pending|delivered → acked`. The dead-agent sweep uses it to close the
    /// reactor starts of a dead agent. It does this before it moves the other
    /// rows of the agent. A start carries the epoch of its owner, so no other
    /// agent can take it. Returns how many rows it closed.
    pub async fn close_open_rows_of_kind(
        &self,
        recipient: &str,
        kind: &str,
    ) -> Result<usize, ValidationError> {
        let (recipient, kind) = (recipient.to_string(), kind.to_string());
        let now = UniversalTimestamp::now();
        let closed: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                delivery_outbox::table
                    .filter(delivery_outbox::recipient.eq(&recipient))
                    .filter(delivery_outbox::kind.eq(&kind))
                    .filter(delivery_outbox::delivery_state.ne(STATE_ACKED)),
            )
            .set((
                delivery_outbox::delivery_state.eq(STATE_ACKED),
                delivery_outbox::acked_at.eq(Some(now)),
            ))
            .execute(conn)
        })
        .map_err(ValidationError::from)?;
        Ok(closed)
    }

    #[cfg(feature = "server-internal")]
    /// `pending|delivered → acked` for an ack that a client sent
    /// (CLOACINA-T-1052). The recipient of the row must be `recipient`, in
    /// `tenant_id` (`None` matches a row with no tenant). The filter is in the
    /// update itself. After the client got a row,
    /// [`reassign_open_rows`](Self::reassign_open_rows) can give it to another
    /// recipient. Then an ack from the old recipient does not close it.
    ///
    /// Returns whether this call acked a row. `false` means: no such row, a row
    /// of another recipient or tenant, or a row with an ack already. The
    /// caller tells them apart with [`get`](Self::get).
    ///
    /// [`mark_acked`](Self::mark_acked) has no such filter: it is for code
    /// of the server that read the row itself.
    pub async fn mark_acked_for(
        &self,
        id: i64,
        recipient: &str,
        tenant_id: Option<&str>,
    ) -> Result<bool, ValidationError> {
        let now = UniversalTimestamp::now();
        let recipient = recipient.to_string();
        let tenant_id = tenant_id.map(|s| s.to_string());
        let affected = crate::interact_on_backend!(self.dal, |conn| {
            let base = delivery_outbox::table
                .filter(delivery_outbox::id.eq(id))
                .filter(delivery_outbox::recipient.eq(recipient))
                .filter(delivery_outbox::delivery_state.ne(STATE_ACKED));
            let set = (
                delivery_outbox::delivery_state.eq(STATE_ACKED),
                delivery_outbox::acked_at.eq(Some(now)),
            );
            match tenant_id {
                Some(t) => diesel::update(base.filter(delivery_outbox::tenant_id.eq(t)))
                    .set(set)
                    .execute(conn),
                None => diesel::update(base.filter(delivery_outbox::tenant_id.is_null()))
                    .set(set)
                    .execute(conn),
            }
        })
        .map_err(ValidationError::from)?;
        Ok(affected == 1)
    }

    #[cfg(feature = "server-internal")]
    /// `delivered → pending`: redelivery path (sweeper reclaim / reconnect resync).
    pub async fn reset_to_pending(&self, id: i64) -> Result<(), ValidationError> {
        let affected = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                delivery_outbox::table
                    .filter(delivery_outbox::id.eq(id))
                    .filter(delivery_outbox::delivery_state.eq(STATE_DELIVERED)),
            )
            .set(delivery_outbox::delivery_state.eq(STATE_PENDING))
            .execute(conn)
        })
        .map_err(ValidationError::from)?;
        transition_result(id, STATE_DELIVERED, STATE_PENDING, affected)
    }

    #[cfg(feature = "server-internal")]
    /// Reset every `delivered` row for `(recipient, tenant_id)` back to
    /// `pending`. The WebSocket reconnect (CLOACINA-T-0627) calls it. The relay then
    /// pushes the stuck `delivered` rows again through its normal sink path.
    /// Thus no separate resync in the handler races the relay. Returns the
    /// number of rows reset.
    ///
    /// `tenant_id = None` matches rows where the column is NULL.
    pub async fn reset_delivered_to_pending_for_recipient(
        &self,
        recipient: &str,
        tenant_id: Option<&str>,
    ) -> Result<usize, ValidationError> {
        let recipient = recipient.to_string();
        let tenant_id = tenant_id.map(|s| s.to_string());
        crate::interact_on_backend!(self.dal, |conn| {
            // diesel: branch on the tenant filter because Option doesn't auto-map to IS NULL.
            let base = delivery_outbox::table
                .filter(delivery_outbox::recipient.eq(recipient))
                .filter(delivery_outbox::delivery_state.eq(STATE_DELIVERED));
            match tenant_id {
                Some(t) => diesel::update(base.filter(delivery_outbox::tenant_id.eq(t)))
                    .set(delivery_outbox::delivery_state.eq(STATE_PENDING))
                    .execute(conn),
                None => diesel::update(base.filter(delivery_outbox::tenant_id.is_null()))
                    .set(delivery_outbox::delivery_state.eq(STATE_PENDING))
                    .execute(conn),
            }
        })
        .map_err(ValidationError::from)
    }

    #[cfg(feature = "server-internal")]
    /// Reassign every row that is not `acked` from `from_recipient` to
    /// `to_recipient`. The rows go back to `pending`, with no `delivered_at`.
    /// The relay then pushes them to the new recipient (CLOACINA-T-0634
    /// dead-agent reclaim).
    ///
    /// The fleet heartbeat sweeper calls it when it evicts an agent. The work
    /// packets in flight (for `agent:<deadId>`) go to a live agent. Otherwise
    /// they stay on a recipient with no connection, and spin on `NoRoute` with
    /// no end. The work keeps its `task_execution_id`, so the waiting
    /// rendezvous of the `FleetExecutor` gets the result of the new agent.
    ///
    /// Returns the number of rows reassigned. OQ-2: a "dead" agent can be
    /// alive behind a network partition. Then the work can run two times. The
    /// thread executor has the same at-least-once rule on heartbeat loss. This
    /// is deliberate (see initiative OQ-2).
    pub async fn reassign_open_rows(
        &self,
        from_recipient: &str,
        to_recipient: &str,
    ) -> Result<usize, ValidationError> {
        let from_recipient = from_recipient.to_string();
        let to_recipient = to_recipient.to_string();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                delivery_outbox::table
                    .filter(delivery_outbox::recipient.eq(from_recipient))
                    .filter(delivery_outbox::delivery_state.ne(STATE_ACKED)),
            )
            .set((
                delivery_outbox::recipient.eq(to_recipient),
                delivery_outbox::delivery_state.eq(STATE_PENDING),
                delivery_outbox::delivered_at
                    .eq(None::<crate::database::universal_types::UniversalTimestamp>),
            ))
            .execute(conn)
        })
        .map_err(ValidationError::from)
    }

    // ── queries ────────────────────────────────────────────────────

    #[cfg(feature = "server-internal")]
    /// One row by id, in any state. `None` when no row has the id.
    pub async fn get(&self, id: i64) -> Result<Option<DeliveryOutbox>, ValidationError> {
        let row: Option<UnifiedDeliveryOutbox> = crate::interact_on_backend!(self.dal, |conn| {
            delivery_outbox::table
                .filter(delivery_outbox::id.eq(id))
                .first(conn)
                .optional()
        })?;
        Ok(row.map(to_domain))
    }

    #[cfg(feature = "server-internal")]
    /// The open (not acked) rows for `recipient`, in id order, so that a replay
    /// is deterministic (relay drain, reconnect resync).
    pub async fn list_open_for_recipient(
        &self,
        recipient: &str,
        limit: i64,
    ) -> Result<Vec<DeliveryOutbox>, ValidationError> {
        let recipient = recipient.to_string();
        let rows: Vec<UnifiedDeliveryOutbox> = crate::interact_on_backend!(self.dal, |conn| {
            delivery_outbox::table
                .filter(delivery_outbox::recipient.eq(recipient))
                .filter(delivery_outbox::delivery_state.ne(STATE_ACKED))
                .order(delivery_outbox::id.asc())
                .limit(limit)
                .load(conn)
        })?;
        Ok(rows.into_iter().map(to_domain).collect())
    }

    /// The rows in the `pending` state for all recipients, oldest first: the
    /// drain query of the relay (CLOACINA-T-0626). The result has no `delivered` rows.
    /// They wait for an ack or a sweeper reclaim, not for a new delivery on a
    /// wake.
    ///
    /// The result has no run-finished notices (`run_alerts`). No sink
    /// delivers them, and the alert sender of the server reads them by
    /// recipient. A backlog of them would fill the batch of the relay
    /// (CLOACINA-T-1024).
    pub async fn list_pending(&self, limit: i64) -> Result<Vec<DeliveryOutbox>, ValidationError> {
        let rows: Vec<UnifiedDeliveryOutbox> = crate::interact_on_backend!(self.dal, |conn| {
            delivery_outbox::table
                .filter(delivery_outbox::delivery_state.eq(STATE_PENDING))
                .filter(delivery_outbox::recipient.ne(crate::run_alerts::RECIPIENT))
                .order(delivery_outbox::id.asc())
                .limit(limit)
                .load(conn)
        })?;
        Ok(rows.into_iter().map(to_domain).collect())
    }

    #[cfg(feature = "server-internal")]
    /// The stuck rows, oldest first: the scan of the safety-net sweeper
    /// (CLOACINA-T-0628). A `pending` row counts as stuck when its enqueue is before `cutoff`.
    /// A `delivered` row counts as stuck when its last delivery is before `cutoff`
    /// (CLOACINA-T-1011). A renewal of its lease
    /// ([`renew_delivered`](Self::renew_delivered)) counts as a delivery. Thus
    /// a recipient that still works on a row keeps it out of this scan.
    ///
    /// The result has no run-finished notices (`run_alerts`): the
    /// alert sender of the server does its own retry of them (CLOACINA-T-1024).
    pub async fn list_stuck(
        &self,
        cutoff: UniversalTimestamp,
        limit: i64,
    ) -> Result<Vec<DeliveryOutbox>, ValidationError> {
        let rows: Vec<UnifiedDeliveryOutbox> = crate::interact_on_backend!(self.dal, |conn| {
            delivery_outbox::table
                .filter(delivery_outbox::recipient.ne(crate::run_alerts::RECIPIENT))
                .filter(
                    delivery_outbox::delivery_state
                        .eq(STATE_PENDING)
                        .and(delivery_outbox::created_at.lt(cutoff))
                        .or(delivery_outbox::delivery_state.eq(STATE_DELIVERED).and(
                            delivery_outbox::delivered_at.lt(cutoff).or(
                                delivery_outbox::delivered_at
                                    .is_null()
                                    .and(delivery_outbox::created_at.lt(cutoff)),
                            ),
                        )),
                )
                .order(delivery_outbox::created_at.asc())
                .limit(limit)
                .load(conn)
        })?;
        Ok(rows.into_iter().map(to_domain).collect())
    }

    #[cfg(feature = "server-internal")]
    /// Renew the lease of the `delivered` rows in `ids` for `recipient`. The
    /// function stamps `delivered_at = now`, so [`list_stuck`](Self::list_stuck)
    /// leaves them alone for one more threshold (CLOACINA-T-1011, CLOACINA-A-0016).
    ///
    /// A fleet agent acks a work packet only when the work ends. Until then,
    /// the open row marks work in flight for the dead-agent reclaim
    /// ([`reassign_open_rows`](Self::reassign_open_rows)). The heartbeat of the
    /// agent names the rows that it works on and comes here. The `recipient`
    /// filter stops one agent from a renewal of the rows of another. The
    /// function does not change rows in other states, or ids that do not
    /// exist. Returns the number of rows renewed.
    pub async fn renew_delivered(
        &self,
        recipient: &str,
        ids: &[i64],
    ) -> Result<usize, ValidationError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let recipient = recipient.to_string();
        let ids = ids.to_vec();
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                delivery_outbox::table
                    .filter(delivery_outbox::recipient.eq(recipient))
                    .filter(delivery_outbox::id.eq_any(ids))
                    .filter(delivery_outbox::delivery_state.eq(STATE_DELIVERED)),
            )
            .set(delivery_outbox::delivered_at.eq(Some(now)))
            .execute(conn)
        })
        .map_err(ValidationError::from)
    }

    #[cfg(feature = "server-internal")]
    /// Deletes up to `limit` `acked` rows whose ack is older than `cutoff`
    /// (CLOACINA-T-1023). An acked row is terminal: nothing reads it again, so
    /// it only has to outlive the ack long enough to help debugging.
    ///
    /// The function clamps `limit` to `1..=5000`: the ids travel as bind
    /// parameters on SQLite. The delete repeats the `acked` filter, so it can
    /// only remove acked rows. Returns the rows removed; fewer than `limit`
    /// means that no older row remains.
    pub async fn delete_acked_older_than(
        &self,
        cutoff: UniversalTimestamp,
        limit: i64,
    ) -> Result<usize, ValidationError> {
        let limit = limit.clamp(1, 5_000);
        let deleted: usize = crate::interact_on_backend!(self.dal, |conn| {
            let ids: Vec<i64> = delivery_outbox::table
                .filter(delivery_outbox::delivery_state.eq(STATE_ACKED))
                .filter(delivery_outbox::acked_at.lt(cutoff))
                .select(delivery_outbox::id)
                .limit(limit)
                .load(conn)?;
            if ids.is_empty() {
                return Ok(0);
            }
            diesel::delete(
                delivery_outbox::table
                    .filter(delivery_outbox::id.eq_any(ids))
                    .filter(delivery_outbox::delivery_state.eq(STATE_ACKED)),
            )
            .execute(conn)
        })?;
        Ok(deleted)
    }
}

/// The methods that only the sweeper of the server uses (CLOACINA-T-1449).
#[cfg(feature = "server-internal")]
impl<'a> DeliveryOutboxDAL<'a> {
    /// The count of open (not acked) rows: the outbox depth for monitoring (CLOACINA-T-0628).
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn count_open(&self) -> Result<i64, ValidationError> {
        let count: i64 = crate::interact_on_backend!(self.dal, |conn| {
            delivery_outbox::table
                .filter(delivery_outbox::delivery_state.ne(STATE_ACKED))
                .count()
                .get_result(conn)
        })?;
        Ok(count)
    }
}

/// Builds the insertable row for a new `pending` outbox entry.
fn build_insert(new: NewDeliveryOutbox) -> NewUnifiedDeliveryOutbox {
    NewUnifiedDeliveryOutbox {
        recipient: new.recipient,
        kind: new.kind,
        tenant_id: new.tenant_id,
        payload: UniversalBinary::from(new.payload),
        delivery_state: STATE_PENDING.to_string(),
        delivery_attempts: 0,
        created_at: UniversalTimestamp::now(),
    }
}

/// Maps the row count of a compare-and-set update to a transition result.
/// One changed row means that the transition applied. Any other count means
/// that the row was not in the `from` state, or does not exist: an error.
fn transition_result(
    id: i64,
    from: &str,
    to: &str,
    affected: usize,
) -> Result<(), ValidationError> {
    if affected == 1 {
        Ok(())
    } else {
        Err(ValidationError::InvalidStateTransition {
            id,
            from: from.to_string(),
            to: to.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    #[cfg(feature = "sqlite")]
    async fn unique_dal() -> DAL {
        let url = format!(
            "file:delivery_outbox_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    #[cfg(feature = "sqlite")]
    fn new_row(recipient: &str) -> NewDeliveryOutbox {
        NewDeliveryOutbox {
            recipient: recipient.to_string(),
            kind: "work".to_string(),
            tenant_id: None,
            payload: b"hello".to_vec(),
        }
    }

    #[cfg(feature = "sqlite")]
    fn row_of(recipient: &str, tenant: Option<&str>) -> NewDeliveryOutbox {
        NewDeliveryOutbox {
            tenant_id: tenant.map(str::to_string),
            ..new_row(recipient)
        }
    }

    /// CLOACINA-T-1052: a client ack applies only to a row addressed to the
    /// connection's own recipient and tenant.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_client_ack_needs_the_recipient_and_the_tenant_of_the_row() {
        let dal = unique_dal().await;
        let outbox = dal.delivery_outbox();
        let row = outbox
            .enqueue(row_of("agent:a1", Some("t1")))
            .await
            .unwrap();
        outbox.mark_delivered(row.id).await.unwrap();

        // Another recipient of the same tenant.
        assert!(
            !outbox
                .mark_acked_for(row.id, "agent:a2", Some("t1"))
                .await
                .unwrap()
        );
        // The same recipient name in another tenant.
        assert!(
            !outbox
                .mark_acked_for(row.id, "agent:a1", Some("t2"))
                .await
                .unwrap()
        );
        // A connection with no tenant.
        assert!(
            !outbox
                .mark_acked_for(row.id, "agent:a1", None)
                .await
                .unwrap()
        );
        let still = outbox.get(row.id).await.unwrap().unwrap();
        assert_eq!(still.delivery_state, STATE_DELIVERED);
        assert!(still.acked_at.is_none());

        // Its own recipient and tenant.
        assert!(
            outbox
                .mark_acked_for(row.id, "agent:a1", Some("t1"))
                .await
                .unwrap()
        );
        let acked = outbox.get(row.id).await.unwrap().unwrap();
        assert_eq!(acked.delivery_state, STATE_ACKED);
        assert!(acked.acked_at.is_some());
        // A second ack and an unknown id change nothing.
        assert!(
            !outbox
                .mark_acked_for(row.id, "agent:a1", Some("t1"))
                .await
                .unwrap()
        );
        assert!(
            !outbox
                .mark_acked_for(row.id + 1000, "agent:a1", Some("t1"))
                .await
                .unwrap()
        );
        assert!(outbox.get(row.id + 1000).await.unwrap().is_none());
    }

    /// CLOACINA-T-1052: only a connection with no tenant can ack a row with no
    /// tenant. A client can ack a pending row: the ack can arrive before the
    /// relay marks the row delivered.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_client_ack_of_a_row_with_no_tenant() {
        let dal = unique_dal().await;
        let outbox = dal.delivery_outbox();
        let row = outbox
            .enqueue(row_of("exec_events:e1", None))
            .await
            .unwrap();
        assert!(
            !outbox
                .mark_acked_for(row.id, "exec_events:e1", Some("t1"))
                .await
                .unwrap()
        );
        assert!(
            outbox
                .mark_acked_for(row.id, "exec_events:e1", None)
                .await
                .unwrap()
        );
    }

    /// CLOACINA-T-1052: after an eviction the packet belongs to the new
    /// agent. The old agent's ack no longer applies; the new agent's does.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_client_ack_follows_a_retargeted_row() {
        let dal = unique_dal().await;
        let outbox = dal.delivery_outbox();
        let row = outbox
            .enqueue(row_of("agent:dead", Some("t1")))
            .await
            .unwrap();
        outbox.mark_delivered(row.id).await.unwrap();
        assert_eq!(
            outbox
                .reassign_open_rows("agent:dead", "agent:live")
                .await
                .unwrap(),
            1
        );
        assert!(
            !outbox
                .mark_acked_for(row.id, "agent:dead", Some("t1"))
                .await
                .unwrap(),
            "the evicted agent cannot ack the packet away from the new one"
        );
        assert!(
            outbox
                .mark_acked_for(row.id, "agent:live", Some("t1"))
                .await
                .unwrap()
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_enqueue_starts_pending() {
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();
        assert_eq!(row.delivery_state, STATE_PENDING);
        assert_eq!(row.delivery_attempts, 0);
        assert_eq!(row.payload, b"hello".to_vec());
        assert!(row.delivered_at.is_none());
        assert!(row.acked_at.is_none());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_reassign_open_rows_retargets_and_resets() {
        // CLOACINA-T-0634 dead-agent reclaim: a delivered-but-unacked row for a
        // dead agent is re-targeted to a live agent and reset to pending.
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(new_row("agent:dead"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();

        // An acked row for the same dead agent must NOT be reassigned.
        let acked = dal
            .delivery_outbox()
            .enqueue(new_row("agent:dead"))
            .await
            .unwrap();
        dal.delivery_outbox()
            .mark_delivered(acked.id)
            .await
            .unwrap();
        dal.delivery_outbox().mark_acked(acked.id).await.unwrap();

        let moved = dal
            .delivery_outbox()
            .reassign_open_rows("agent:dead", "agent:live")
            .await
            .unwrap();
        assert_eq!(moved, 1, "only the non-acked row is reassigned");

        // The reassigned row is now pending + addressed to the live agent.
        let live_open = dal
            .delivery_outbox()
            .list_open_for_recipient("agent:live", 10)
            .await
            .unwrap();
        assert_eq!(live_open.len(), 1);
        assert_eq!(live_open[0].id, row.id);
        assert_eq!(live_open[0].delivery_state, STATE_PENDING);
        assert!(live_open[0].delivered_at.is_none());

        // The dead recipient has no remaining open rows.
        let dead_open = dal
            .delivery_outbox()
            .list_open_for_recipient("agent:dead", 10)
            .await
            .unwrap();
        assert!(dead_open.is_empty());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_full_lifecycle_pending_delivered_acked() {
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();

        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();
        dal.delivery_outbox().mark_acked(row.id).await.unwrap();

        // Acked rows leave the open set.
        let open = dal
            .delivery_outbox()
            .list_open_for_recipient("agent:1", 10)
            .await
            .unwrap();
        assert!(open.is_empty());
        assert_eq!(dal.delivery_outbox().count_open().await.unwrap(), 0);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_mark_delivered_increments_attempts_and_stamps() {
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();

        let open = dal
            .delivery_outbox()
            .list_open_for_recipient("agent:1", 10)
            .await
            .unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].delivery_state, STATE_DELIVERED);
        assert_eq!(open[0].delivery_attempts, 1);
        assert!(open[0].delivered_at.is_some());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_redelivery_resets_then_redelivers_incrementing_attempts() {
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();
        dal.delivery_outbox()
            .reset_to_pending(row.id)
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();

        let open = dal
            .delivery_outbox()
            .list_open_for_recipient("agent:1", 10)
            .await
            .unwrap();
        assert_eq!(open[0].delivery_attempts, 2);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_ack_on_pending_succeeds_for_relay_recipient_race() {
        // Race: on localhost the recipient can ack a pushed row before the
        // relay's own `mark_delivered` CAS lands. `mark_acked` therefore
        // accepts BOTH `pending` and `delivered` as valid source states —
        // either way the recipient saw the row, which is the only thing the
        // ack is asserting.
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_acked(row.id).await.unwrap();

        // Row is `acked` and stops appearing in the open set.
        assert!(
            dal.delivery_outbox()
                .list_open_for_recipient("agent:1", 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_invalid_transition_rejected() {
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();

        // Resetting a pending row is not permitted (reset is `delivered → pending` only).
        let err = dal
            .delivery_outbox()
            .reset_to_pending(row.id)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ValidationError::InvalidStateTransition { .. }
        ));

        // Once acked, the row is terminal — further state changes are rejected.
        dal.delivery_outbox().mark_acked(row.id).await.unwrap();
        let err = dal.delivery_outbox().mark_acked(row.id).await.unwrap_err();
        assert!(matches!(
            err,
            ValidationError::InvalidStateTransition { .. }
        ));
        let err = dal
            .delivery_outbox()
            .mark_delivered(row.id)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ValidationError::InvalidStateTransition { .. }
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_list_open_for_recipient_isolates_and_orders() {
        let dal = unique_dal().await;
        let r1 = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();
        let _r2 = dal
            .delivery_outbox()
            .enqueue(new_row("agent:2"))
            .await
            .unwrap();
        let r3 = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();

        let open = dal
            .delivery_outbox()
            .list_open_for_recipient("agent:1", 10)
            .await
            .unwrap();
        assert_eq!(open.len(), 2);
        // ordered by id ascending
        assert_eq!(open[0].id, r1.id);
        assert_eq!(open[1].id, r3.id);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_reset_delivered_to_pending_isolates_by_recipient_and_tenant() {
        let dal = unique_dal().await;
        let make = |recipient: &str, tenant: Option<&str>| NewDeliveryOutbox {
            recipient: recipient.to_string(),
            kind: "work".to_string(),
            tenant_id: tenant.map(|s| s.to_string()),
            payload: b"x".to_vec(),
        };

        let target = dal
            .delivery_outbox()
            .enqueue(make("agent:1", Some("t1")))
            .await
            .unwrap();
        let other_recipient = dal
            .delivery_outbox()
            .enqueue(make("agent:2", Some("t1")))
            .await
            .unwrap();
        let other_tenant = dal
            .delivery_outbox()
            .enqueue(make("agent:1", Some("t2")))
            .await
            .unwrap();
        let global = dal
            .delivery_outbox()
            .enqueue(make("agent:1", None))
            .await
            .unwrap();

        // Mark all four delivered (simulating a prior push that was never acked).
        for id in [target.id, other_recipient.id, other_tenant.id, global.id] {
            dal.delivery_outbox().mark_delivered(id).await.unwrap();
        }

        // Reset only ("agent:1", "t1") — the auth context for a hypothetical reconnect.
        let n = dal
            .delivery_outbox()
            .reset_delivered_to_pending_for_recipient("agent:1", Some("t1"))
            .await
            .unwrap();
        assert_eq!(
            n, 1,
            "only the matching (recipient, tenant) row should reset"
        );

        // Inspect all "agent:1" rows: target -> pending; other_tenant and global -> still delivered.
        let agent1_rows = dal
            .delivery_outbox()
            .list_open_for_recipient("agent:1", 10)
            .await
            .unwrap();
        assert_eq!(agent1_rows.len(), 3);
        let by_id = |id: i64| agent1_rows.iter().find(|r| r.id == id).unwrap();
        assert_eq!(by_id(target.id).delivery_state, STATE_PENDING);
        assert_eq!(by_id(other_tenant.id).delivery_state, STATE_DELIVERED);
        assert_eq!(by_id(global.id).delivery_state, STATE_DELIVERED);

        // Other recipient is untouched.
        let agent2_rows = dal
            .delivery_outbox()
            .list_open_for_recipient("agent:2", 10)
            .await
            .unwrap();
        assert_eq!(agent2_rows.len(), 1);
        assert_eq!(agent2_rows[0].delivery_state, STATE_DELIVERED);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_reset_delivered_to_pending_matches_null_tenant() {
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(NewDeliveryOutbox {
                recipient: "global:1".to_string(),
                kind: "work".to_string(),
                tenant_id: None,
                payload: b"x".to_vec(),
            })
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();

        let n = dal
            .delivery_outbox()
            .reset_delivered_to_pending_for_recipient("global:1", None)
            .await
            .unwrap();
        assert_eq!(n, 1, "reset must match NULL tenant via IS NULL, not = NULL");

        // And Some("anything") must NOT match a NULL-tenant row.
        let row2 = dal
            .delivery_outbox()
            .enqueue(NewDeliveryOutbox {
                recipient: "global:2".to_string(),
                kind: "work".to_string(),
                tenant_id: None,
                payload: b"x".to_vec(),
            })
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row2.id).await.unwrap();
        let n = dal
            .delivery_outbox()
            .reset_delivered_to_pending_for_recipient("global:2", Some("t1"))
            .await
            .unwrap();
        assert_eq!(n, 0, "Some(tenant) must not match a NULL-tenant row");
    }

    #[cfg(feature = "sqlite")]
    async fn cutoff_now() -> UniversalTimestamp {
        // A gap on each side, so a timestamp taken before is below the cutoff
        // and one taken after is above it.
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let c = UniversalTimestamp::now();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        c
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_list_stuck_judges_a_delivered_row_by_its_delivery_time() {
        // CLOACINA-T-1011: an old row that was delivered a moment ago is not stuck.
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();
        let cutoff = cutoff_now().await;
        // Enqueued before the cutoff and still pending: stuck.
        let stuck = dal.delivery_outbox().list_stuck(cutoff, 10).await.unwrap();
        assert_eq!(stuck.len(), 1);
        // Delivered after the cutoff: not stuck.
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();
        let stuck = dal.delivery_outbox().list_stuck(cutoff, 10).await.unwrap();
        assert!(stuck.is_empty(), "a fresh delivery is not stuck: {stuck:?}");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_renew_delivered_keeps_a_row_out_of_the_stuck_scan() {
        // CLOACINA-T-1011: the heartbeat of the agent renews the lease.
        let dal = unique_dal().await;
        let row = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_delivered(row.id).await.unwrap();
        let cutoff = cutoff_now().await;
        let stuck = dal.delivery_outbox().list_stuck(cutoff, 10).await.unwrap();
        assert_eq!(stuck.len(), 1, "delivered before the cutoff: stuck");

        // Another agent cannot renew the row.
        let n = dal
            .delivery_outbox()
            .renew_delivered("agent:2", &[row.id])
            .await
            .unwrap();
        assert_eq!(n, 0);
        let stuck = dal.delivery_outbox().list_stuck(cutoff, 10).await.unwrap();
        assert_eq!(stuck.len(), 1);

        // Its own agent renews it: the row leaves the scan.
        let n = dal
            .delivery_outbox()
            .renew_delivered("agent:1", &[row.id, 999_999])
            .await
            .unwrap();
        assert_eq!(n, 1);
        let stuck = dal.delivery_outbox().list_stuck(cutoff, 10).await.unwrap();
        assert!(stuck.is_empty());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_renew_delivered_leaves_pending_and_acked_rows() {
        let dal = unique_dal().await;
        let pending = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();
        let acked = dal
            .delivery_outbox()
            .enqueue(new_row("agent:1"))
            .await
            .unwrap();
        dal.delivery_outbox().mark_acked(acked.id).await.unwrap();
        let n = dal
            .delivery_outbox()
            .renew_delivered("agent:1", &[pending.id, acked.id])
            .await
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(
            dal.delivery_outbox()
                .renew_delivered("agent:1", &[])
                .await
                .unwrap(),
            0
        );
    }

    /// Backdates the ack of one row (CLOACINA-T-1023 tests).
    #[cfg(feature = "sqlite")]
    async fn backdate_ack(dal: &DAL, id: i64, seconds: i64) {
        let at = UniversalTimestamp::from(chrono::Utc::now() - chrono::Duration::seconds(seconds));
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(delivery_outbox::table.filter(delivery_outbox::id.eq(id)))
                .set(delivery_outbox::acked_at.eq(Some(at)))
                .execute(conn)
        })
        .unwrap();
    }

    #[cfg(feature = "sqlite")]
    async fn total_rows(dal: &DAL) -> i64 {
        crate::interact_on_backend!(dal, |conn| {
            delivery_outbox::table.count().get_result::<i64>(conn)
        })
        .unwrap()
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_delete_acked_older_than_removes_only_old_acked_rows() {
        let dal = unique_dal().await;
        let outbox = dal.delivery_outbox();
        let old_acked = outbox.enqueue(new_row("agent:1")).await.unwrap();
        let fresh_acked = outbox.enqueue(new_row("agent:1")).await.unwrap();
        let old_pending = outbox.enqueue(new_row("agent:1")).await.unwrap();
        let old_delivered = outbox.enqueue(new_row("agent:1")).await.unwrap();
        outbox.mark_acked(old_acked.id).await.unwrap();
        outbox.mark_acked(fresh_acked.id).await.unwrap();
        outbox.mark_delivered(old_delivered.id).await.unwrap();
        backdate_ack(&dal, old_acked.id, 60).await;

        // Short period: 5 seconds.
        let cutoff = UniversalTimestamp::from(chrono::Utc::now() - chrono::Duration::seconds(5));
        let deleted = outbox.delete_acked_older_than(cutoff, 100).await.unwrap();

        assert_eq!(deleted, 1, "only the row acked 60 seconds ago goes");
        assert_eq!(total_rows(&dal).await, 3);
        // The open rows are untouched, whatever their age.
        let open = outbox.list_open_for_recipient("agent:1", 10).await.unwrap();
        let open_ids: Vec<i64> = open.iter().map(|r| r.id).collect();
        assert_eq!(open_ids, vec![old_pending.id, old_delivered.id]);
        // A second pass finds nothing.
        assert_eq!(
            outbox.delete_acked_older_than(cutoff, 100).await.unwrap(),
            0
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_delete_acked_older_than_is_bounded_by_limit() {
        let dal = unique_dal().await;
        let outbox = dal.delivery_outbox();
        for _ in 0..5 {
            let row = outbox.enqueue(new_row("agent:1")).await.unwrap();
            outbox.mark_acked(row.id).await.unwrap();
            backdate_ack(&dal, row.id, 60).await;
        }
        let cutoff = UniversalTimestamp::from(chrono::Utc::now() - chrono::Duration::seconds(5));

        assert_eq!(outbox.delete_acked_older_than(cutoff, 2).await.unwrap(), 2);
        assert_eq!(total_rows(&dal).await, 3);
        assert_eq!(outbox.delete_acked_older_than(cutoff, 2).await.unwrap(), 2);
        assert_eq!(outbox.delete_acked_older_than(cutoff, 2).await.unwrap(), 1);
        assert_eq!(total_rows(&dal).await, 0);
    }
}
