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

//! Unified WS-ticket DAL (CLOACINA-T-0916).
//!
//! WebSocket auth tickets are single-use and have a short TTL (time to live).
//! The database holds them, so a ticket from one server replica redeems on ANY
//! replica. No session affinity is necessary, as for the OIDC login flow
//! (CLOACINA-T-0801). A client redeems one ticket for each WS connect. Thus one database
//! round trip is fine, and the hot path needs no cache.
//!
//! An **atomic compare-and-set** makes each ticket single-use:
//! `UPDATE ... SET redeemed_at = now WHERE ticket = ? AND redeemed_at IS NULL
//! AND expires_at > now`. Exactly one concurrent redeemer sees
//! `rows_affected == 1`. Each other attempt (replay, expiry, unknown ticket)
//! gets `None`. This works in the same way on both backends. It needs no
//! RETURNING: the winner then reads the row, which only it owns now.

use super::DAL;
use super::models::{NewUnifiedWsTicket, UnifiedWsTicket};
use cloacina::database::schema::unified::ws_tickets;
use cloacina::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};
use cloacina::error::ValidationError;
use diesel::prelude::*;

/// The authenticated-key identity a redeemed ticket carries.
#[derive(Debug, Clone)]
pub struct WsTicketAuth {
    pub key_id: uuid::Uuid,
    pub name: String,
    pub permissions: String,
    pub tenant_id: Option<String>,
    pub is_admin: bool,
}

/// Data access layer for single-use WebSocket auth tickets.
#[derive(Clone)]
pub struct WsTicketDAL<'a> {
    dal: &'a DAL,
}

impl<'a> WsTicketDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Issues a ticket that carries `auth` and is valid for `ttl`. Returns the
    /// ticket string (a new UUID). First, the function deletes the expired rows.
    /// Thus the table stays bounded without a separate sweeper.
    pub async fn issue(
        &self,
        auth: WsTicketAuth,
        ttl: std::time::Duration,
    ) -> Result<String, ValidationError> {
        let ticket = uuid::Uuid::new_v4().to_string();
        let now = UniversalTimestamp::now();
        let expires_at = UniversalTimestamp(
            now.0
                + chrono::Duration::from_std(ttl).unwrap_or_else(|_| chrono::Duration::seconds(60)),
        );
        let row = NewUnifiedWsTicket {
            ticket: ticket.clone(),
            key_id: UniversalUuid(auth.key_id),
            key_name: auth.name,
            permissions: auth.permissions,
            tenant_id: auth.tenant_id,
            is_admin: UniversalBool::new(auth.is_admin),
            created_at: now,
            expires_at,
            redeemed_at: None,
        };
        cloacina::interact_on_backend!(self.dal, |conn| {
            // Opportunistic prune: expired tickets (redeemed or not) are dead
            // weight — delete before inserting the fresh one.
            diesel::delete(ws_tickets::table.filter(ws_tickets::expires_at.lt(now)))
                .execute(conn)?;
            diesel::insert_into(ws_tickets::table)
                .values(&row)
                .execute(conn)
        })
        .map_err(ValidationError::from)?;
        Ok(ticket)
    }

    /// Redeems a ticket (single-use). Returns the auth identity of the ticket
    /// only if the ticket exists, has a future expiry, and has no earlier redemption.
    /// The check is atomic, so exactly one of many concurrent redeemers wins.
    pub async fn redeem(&self, ticket: &str) -> Result<Option<WsTicketAuth>, ValidationError> {
        let ticket = ticket.to_string();
        let now = UniversalTimestamp::now();
        let row: Option<UnifiedWsTicket> = cloacina::interact_on_backend!(self.dal, |conn| {
            // Atomic CAS: only an unredeemed, unexpired row transitions.
            let affected = diesel::update(
                ws_tickets::table
                    .filter(ws_tickets::ticket.eq(&ticket))
                    .filter(ws_tickets::redeemed_at.is_null())
                    .filter(ws_tickets::expires_at.gt(now)),
            )
            .set(ws_tickets::redeemed_at.eq(Some(now)))
            .execute(conn)?;
            if affected == 1 {
                // We won the CAS — the row is exclusively ours to read.
                ws_tickets::table
                    .filter(ws_tickets::ticket.eq(&ticket))
                    .first::<UnifiedWsTicket>(conn)
                    .optional()
            } else {
                Ok(None)
            }
        })
        .map_err(ValidationError::from)?;
        Ok(row.map(|r| WsTicketAuth {
            key_id: r.key_id.0,
            name: r.key_name,
            permissions: r.permissions,
            tenant_id: r.tenant_id,
            is_admin: r.is_admin.into(),
        }))
    }

    /// Deletes all tickets whose `expires_at` has passed. Returns the count.
    /// [`issue`](Self::issue) also does this delete.
    pub async fn prune_expired(&self) -> Result<usize, ValidationError> {
        let now = UniversalTimestamp::now();
        cloacina::interact_on_backend!(self.dal, |conn| {
            diesel::delete(ws_tickets::table.filter(ws_tickets::expires_at.lt(now))).execute(conn)
        })
        .map_err(ValidationError::from)
    }

    /// Deletes every ticket of `tenant_id`, redeemed or not. A ticket carries
    /// the key that it belongs to. Thus tenant removal deletes the tickets when
    /// it revokes the keys (CLOACINA-T-1095). Returns the count.
    pub async fn delete_for_tenant(&self, tenant_id: &str) -> Result<usize, ValidationError> {
        let tenant = tenant_id.to_string();
        cloacina::interact_on_backend!(self.dal, |conn| {
            diesel::delete(ws_tickets::table.filter(ws_tickets::tenant_id.eq(&tenant)))
                .execute(conn)
        })
        .map_err(ValidationError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ServiceDal;
    use cloacina::database::Database;

    #[cfg(feature = "sqlite")]
    fn shared_url() -> String {
        format!(
            "file:ws_tickets_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        )
    }

    #[cfg(feature = "sqlite")]
    async fn dal_for(url: &str) -> DAL {
        let db = Database::new(url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    #[cfg(feature = "sqlite")]
    fn auth(name: &str) -> WsTicketAuth {
        WsTicketAuth {
            key_id: uuid::Uuid::new_v4(),
            name: name.to_string(),
            permissions: "read".to_string(),
            tenant_id: Some("t1".to_string()),
            is_admin: false,
        }
    }

    /// The contract across replicas. A ticket from one DAL handle (replica A)
    /// redeems through a DIFFERENT DAL handle on the same database (replica B).
    /// It redeems only once.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn ticket_issued_on_one_handle_redeems_on_another_once() {
        let url = shared_url();
        let dal_a = dal_for(&url).await;
        // Second Database instance over the same shared-memory DB = replica B.
        let dal_b = DAL::new(Database::new(&url, "", 5));

        let ticket = dal_a
            .ws_tickets()
            .issue(auth("cross-replica"), std::time::Duration::from_secs(60))
            .await
            .unwrap();

        let redeemed = dal_b.ws_tickets().redeem(&ticket).await.unwrap();
        let redeemed = redeemed.expect("ticket minted on A must redeem on B");
        assert_eq!(redeemed.name, "cross-replica");
        assert_eq!(redeemed.tenant_id.as_deref(), Some("t1"));
        assert!(!redeemed.is_admin);

        // Single-use: a replay on EITHER handle fails.
        assert!(dal_a.ws_tickets().redeem(&ticket).await.unwrap().is_none());
        assert!(dal_b.ws_tickets().redeem(&ticket).await.unwrap().is_none());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn unknown_ticket_is_rejected() {
        let dal = dal_for(&shared_url()).await;
        assert!(
            dal.ws_tickets()
                .redeem("not-a-real-ticket")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn expired_ticket_is_rejected_and_pruned() {
        let dal = dal_for(&shared_url()).await;
        let ticket = dal
            .ws_tickets()
            .issue(auth("expiring"), std::time::Duration::ZERO)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        assert!(dal.ws_tickets().redeem(&ticket).await.unwrap().is_none());
        // And the sweeper path removes it.
        assert_eq!(dal.ws_tickets().prune_expired().await.unwrap(), 1);
    }
}
