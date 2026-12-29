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

//! DAL for reactor owner addresses (CLOACINA-T-0851 / CLOACINA-A-0012 Amendment 3).
//!
//! **A routing hint, not ownership.** Only the advisory lock decides who owns
//! a reactor. A row here only gives the address that the last owner
//! published. A read answers "where do I redirect this inject". A stale answer
//! costs one wasted hop, and the fallback covers it: a new redirect, or the
//! delivery outbox. No reader may use a row, or the lack of one, as evidence
//! of ownership.

use super::DAL;
use super::models::NewUnifiedReactorOwnerAddress;
#[cfg(feature = "server-internal")]
use super::models::UnifiedReactorOwnerAddress;
use crate::database::WriteTransaction;
use crate::database::schema::unified::reactor_owner_addresses;
use crate::database::universal_types::UniversalTimestamp;
use crate::error::ValidationError;
use diesel::prelude::*;

/// DAL accessor for the `reactor_owner_addresses` routing-hint table.
pub struct ReactorOwnerAddressesDAL<'a> {
    dal: &'a DAL,
}

impl<'a> ReactorOwnerAddressesDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Publishes (or overwrites) the owner address for a reactor.
    ///
    /// The function deletes and then inserts, and does not upsert. The unique
    /// index is an EXPRESSION index (`COALESCE(tenant_id,'')`). `ON CONFLICT`
    /// cannot target it in the same way on PostgreSQL and SQLite. The delete
    /// and the insert run in one transaction.
    pub async fn publish(
        &self,
        tenant_id: Option<&str>,
        reactor_name: &str,
        address: &str,
    ) -> Result<(), ValidationError> {
        let tenant_owned = tenant_id.map(|t| t.to_string());
        let row = NewUnifiedReactorOwnerAddress {
            tenant_id: tenant_owned.clone(),
            reactor_name: reactor_name.to_string(),
            address: address.to_string(),
            claimed_at: UniversalTimestamp::now(),
        };
        let name_owned = reactor_name.to_string();
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction(|conn| {
                match &tenant_owned {
                    Some(t) => diesel::delete(
                        reactor_owner_addresses::table
                            .filter(reactor_owner_addresses::tenant_id.eq(t))
                            .filter(reactor_owner_addresses::reactor_name.eq(&name_owned)),
                    )
                    .execute(conn)?,
                    None => diesel::delete(
                        reactor_owner_addresses::table
                            .filter(reactor_owner_addresses::tenant_id.is_null())
                            .filter(reactor_owner_addresses::reactor_name.eq(&name_owned)),
                    )
                    .execute(conn)?,
                };
                diesel::insert_into(reactor_owner_addresses::table)
                    .values(&row)
                    .execute(conn)
            })
        })?;
        Ok(())
    }

    /// Removes the address row of a reactor that this replica releases.
    ///
    /// Callers give the address they published. Thus a stale releaser cannot
    /// delete the row of a NEW owner. Without this filter, a release after a
    /// takeover deletes the valid address of the successor. A delete of no row
    /// is a success: in the normal takeover sequence, a new owner already
    /// overwrote the row.
    pub async fn remove_if_ours(
        &self,
        tenant_id: Option<&str>,
        reactor_name: &str,
        our_address: &str,
    ) -> Result<(), ValidationError> {
        let tenant_owned = tenant_id.map(|t| t.to_string());
        let name_owned = reactor_name.to_string();
        let addr_owned = our_address.to_string();
        crate::interact_on_backend!(self.dal, |conn| {
            match &tenant_owned {
                Some(t) => diesel::delete(
                    reactor_owner_addresses::table
                        .filter(reactor_owner_addresses::tenant_id.eq(t))
                        .filter(reactor_owner_addresses::reactor_name.eq(&name_owned))
                        .filter(reactor_owner_addresses::address.eq(&addr_owned)),
                )
                .execute(conn),
                None => diesel::delete(
                    reactor_owner_addresses::table
                        .filter(reactor_owner_addresses::tenant_id.is_null())
                        .filter(reactor_owner_addresses::reactor_name.eq(&name_owned))
                        .filter(reactor_owner_addresses::address.eq(&addr_owned)),
                )
                .execute(conn),
            }
        })?;
        Ok(())
    }

    #[cfg(feature = "server-internal")]
    /// Looks up the published address of a reactor. `None` means "no hint":
    /// callers fall back to the outbox. It does NOT mean that the reactor has
    /// no owner.
    pub async fn lookup(
        &self,
        tenant_id: Option<&str>,
        reactor_name: &str,
    ) -> Result<Option<String>, ValidationError> {
        let tenant_owned = tenant_id.map(|t| t.to_string());
        let name_owned = reactor_name.to_string();
        let row: Option<UnifiedReactorOwnerAddress> =
            crate::interact_on_backend!(self.dal, |conn| {
                match &tenant_owned {
                    Some(t) => reactor_owner_addresses::table
                        .filter(reactor_owner_addresses::tenant_id.eq(t))
                        .filter(reactor_owner_addresses::reactor_name.eq(&name_owned))
                        .first(conn)
                        .optional(),
                    None => reactor_owner_addresses::table
                        .filter(reactor_owner_addresses::tenant_id.is_null())
                        .filter(reactor_owner_addresses::reactor_name.eq(&name_owned))
                        .first(conn)
                        .optional(),
                }
            })?;
        Ok(row.map(|r| r.address))
    }
}

// Gated on sqlite like the sibling DAL tests (login_throttle): these use an
// in-memory sqlite database, which cannot exist in a postgres-only build —
// found as 6 panics in CI's Feature Build (postgres-only) lane.
#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use crate::dal::unified::DAL;
    use crate::database::Database;

    async fn dal() -> DAL {
        let url = format!(
            "file:reactor_owner_addr_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        DAL::new(db)
    }

    #[tokio::test]
    async fn publish_then_lookup_round_trips() {
        let dal = dal().await;
        let d = dal.reactor_owner_addresses();
        d.publish(Some("t1"), "rx", "http://pod-a:8080")
            .await
            .unwrap();
        assert_eq!(
            d.lookup(Some("t1"), "rx").await.unwrap().as_deref(),
            Some("http://pod-a:8080")
        );
    }

    /// A second publish (takeover) must overwrite, not fail and not duplicate.
    #[tokio::test]
    async fn republish_overwrites_the_previous_owner() {
        let dal = dal().await;
        let d = dal.reactor_owner_addresses();
        d.publish(Some("t1"), "rx", "http://pod-a:8080")
            .await
            .unwrap();
        d.publish(Some("t1"), "rx", "http://pod-b:8080")
            .await
            .unwrap();
        assert_eq!(
            d.lookup(Some("t1"), "rx").await.unwrap().as_deref(),
            Some("http://pod-b:8080")
        );
    }

    /// This test covers the takeover race that this API exists for. A STALE
    /// releaser must not delete the row of the successor. Otherwise the sequence
    /// (A claims, A dies, B claims, A's shutdown finally runs) ends with no
    /// address for a reactor that has a healthy owner.
    #[tokio::test]
    async fn stale_release_does_not_remove_the_new_owners_row() {
        let dal = dal().await;
        let d = dal.reactor_owner_addresses();
        d.publish(Some("t1"), "rx", "http://pod-a:8080")
            .await
            .unwrap();
        // B takes over.
        d.publish(Some("t1"), "rx", "http://pod-b:8080")
            .await
            .unwrap();
        // A's late release names ITS address, which no longer matches.
        d.remove_if_ours(Some("t1"), "rx", "http://pod-a:8080")
            .await
            .unwrap();
        assert_eq!(
            d.lookup(Some("t1"), "rx").await.unwrap().as_deref(),
            Some("http://pod-b:8080"),
            "the successor's address must survive a stale release"
        );
    }

    #[tokio::test]
    async fn matching_release_removes_the_row() {
        let dal = dal().await;
        let d = dal.reactor_owner_addresses();
        d.publish(Some("t1"), "rx", "http://pod-a:8080")
            .await
            .unwrap();
        d.remove_if_ours(Some("t1"), "rx", "http://pod-a:8080")
            .await
            .unwrap();
        assert_eq!(d.lookup(Some("t1"), "rx").await.unwrap(), None);
    }

    /// An entry with no tenant and an entry with a tenant are different. Two
    /// tenants can each own a reactor with the same name.
    #[tokio::test]
    async fn tenant_scoping_is_respected() {
        let dal = dal().await;
        let d = dal.reactor_owner_addresses();
        d.publish(None, "rx", "http://pod-a:8080").await.unwrap();
        d.publish(Some("t1"), "rx", "http://pod-b:8080")
            .await
            .unwrap();
        d.publish(Some("t2"), "rx", "http://pod-c:8080")
            .await
            .unwrap();

        assert_eq!(
            d.lookup(None, "rx").await.unwrap().as_deref(),
            Some("http://pod-a:8080")
        );
        assert_eq!(
            d.lookup(Some("t1"), "rx").await.unwrap().as_deref(),
            Some("http://pod-b:8080")
        );
        assert_eq!(
            d.lookup(Some("t2"), "rx").await.unwrap().as_deref(),
            Some("http://pod-c:8080")
        );
    }

    #[tokio::test]
    async fn lookup_of_an_unpublished_reactor_is_none() {
        let dal = dal().await;
        assert_eq!(
            dal.reactor_owner_addresses()
                .lookup(Some("t1"), "ghost")
                .await
                .unwrap(),
            None
        );
    }
}
