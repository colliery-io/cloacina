/*
 *  Copyright 2026 Colliery Software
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

//! The stored checkpoint of each reactor that runs on an agent
//! (CLOACINA-T-1379, CLOACINA-A-0025).
//!
//! The checkpoint is tenant data: this table is in the tenant's schema, and
//! the server reads and writes it through the tenant's pool. The owner agent
//! and the epoch are in the global table `reactor_assignments`. The two
//! tables are in two schemas and two pools, so one transaction cannot hold
//! the compare of the epoch and the write. The row here has its own epoch,
//! and each change is one statement with a compare on it:
//!
//! - [`store`](ReactorCheckpointsDAL::store) writes when the row's epoch is
//!   not above the checkpoint's epoch.
//! - [`start_from`](ReactorCheckpointsDAL::start_from) raises the row's
//!   epoch to the epoch of the owner that starts, then reads the state.
//!
//! An owner starts only from `start_from`. After it, a checkpoint of an
//! older epoch fails the compare of its own write. A checkpoint of an older
//! epoch that an owner wrote before it is the state that `start_from` reads.
//! So an owner that lost the reactor never writes over a newer checkpoint.
//! And the next owner starts from each checkpoint that the table holds.
//!
//! The caller reads the global row first. It refuses an agent that is not the
//! owner at that epoch. An epoch names one owner, because each placement
//! raises it.

use super::DAL;
use cloacina::database::schema::unified::reactor_checkpoints;
use cloacina::database::universal_types::{UniversalBinary, UniversalTimestamp};
use cloacina::error::ValidationError;
use diesel::prelude::*;

/// Data access layer for the reactor checkpoints. Call it on the DAL of the
/// reactor's tenant.
#[derive(Clone)]
pub struct ReactorCheckpointsDAL<'a> {
    dal: &'a DAL,
}

impl<'a> ReactorCheckpointsDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Store the checkpoint of the owner at `epoch`. One statement: the
    /// write happens only when the row's epoch is not above `epoch`, and the
    /// row then has `epoch`. Returns `false` when an owner of a later epoch
    /// started from the row or wrote it: the call stores nothing.
    pub async fn store(
        &self,
        tenant_id: &str,
        reactor_name: &str,
        epoch: i64,
        version: i64,
        state: Vec<u8>,
    ) -> Result<bool, ValidationError> {
        let (tenant, reactor) = (tenant_id.to_string(), reactor_name.to_string());
        let state = UniversalBinary::from(state);
        let now = UniversalTimestamp::now();
        let stored: usize = cloacina::interact_on_backend!(self.dal, |conn| {
            let write = diesel::insert_into(reactor_checkpoints::table)
                .values((
                    reactor_checkpoints::tenant_id.eq(&tenant),
                    reactor_checkpoints::reactor_name.eq(&reactor),
                    reactor_checkpoints::epoch.eq(epoch),
                    reactor_checkpoints::version.eq(Some(version)),
                    reactor_checkpoints::state.eq(Some(state.clone())),
                    reactor_checkpoints::stored_at.eq(Some(now)),
                ))
                .on_conflict((
                    reactor_checkpoints::tenant_id,
                    reactor_checkpoints::reactor_name,
                ))
                .do_update()
                .set((
                    reactor_checkpoints::epoch.eq(epoch),
                    reactor_checkpoints::version.eq(Some(version)),
                    reactor_checkpoints::state.eq(Some(state.clone())),
                    reactor_checkpoints::stored_at.eq(Some(now)),
                ));
            // `ON CONFLICT .. DO UPDATE .. WHERE`: the compare of the epoch.
            diesel::query_dsl::methods::FilterDsl::filter(
                write,
                reactor_checkpoints::epoch.le(epoch),
            )
            .execute(conn)
        })?;
        Ok(stored == 1)
    }

    /// The checkpoint that the owner at `epoch` starts from. First the call
    /// raises the epoch of the row to `epoch`, in one statement. It makes the
    /// row when the reactor has none. After this call, the table does not
    /// store a checkpoint of an earlier owner. `None`: an owner of a later
    /// epoch has the row, and the caller does not start the reactor.
    /// `Some(None)`: the row holds no checkpoint yet.
    pub async fn start_from(
        &self,
        tenant_id: &str,
        reactor_name: &str,
        epoch: i64,
    ) -> Result<Option<Option<Vec<u8>>>, ValidationError> {
        let (tenant, reactor) = (tenant_id.to_string(), reactor_name.to_string());
        let row: (i64, Option<UniversalBinary>) =
            cloacina::interact_on_backend!(self.dal, |conn| {
                let raise = diesel::insert_into(reactor_checkpoints::table)
                    .values((
                        reactor_checkpoints::tenant_id.eq(&tenant),
                        reactor_checkpoints::reactor_name.eq(&reactor),
                        reactor_checkpoints::epoch.eq(epoch),
                    ))
                    .on_conflict((
                        reactor_checkpoints::tenant_id,
                        reactor_checkpoints::reactor_name,
                    ))
                    .do_update()
                    .set(reactor_checkpoints::epoch.eq(epoch));
                diesel::query_dsl::methods::FilterDsl::filter(
                    raise,
                    reactor_checkpoints::epoch.lt(epoch),
                )
                .execute(conn)?;
                // The fence is up: this read has each checkpoint of an older
                // epoch that was stored.
                reactor_checkpoints::table
                    .filter(reactor_checkpoints::tenant_id.eq(&tenant))
                    .filter(reactor_checkpoints::reactor_name.eq(&reactor))
                    .select((reactor_checkpoints::epoch, reactor_checkpoints::state))
                    .first(conn)
            })?;
        if row.0 != epoch {
            return Ok(None);
        }
        Ok(Some(row.1.map(|b| b.into_inner())))
    }

    /// The stored row of the reactor: the epoch, the owner's count of the
    /// checkpoint and the state. Changes nothing.
    pub async fn get(
        &self,
        tenant_id: &str,
        reactor_name: &str,
    ) -> Result<Option<StoredCheckpoint>, ValidationError> {
        let (tenant, reactor) = (tenant_id.to_string(), reactor_name.to_string());
        let row: Option<(i64, Option<i64>, Option<UniversalBinary>)> =
            cloacina::interact_on_backend!(self.dal, |conn| {
                reactor_checkpoints::table
                    .filter(reactor_checkpoints::tenant_id.eq(&tenant))
                    .filter(reactor_checkpoints::reactor_name.eq(&reactor))
                    .select((
                        reactor_checkpoints::epoch,
                        reactor_checkpoints::version,
                        reactor_checkpoints::state,
                    ))
                    .first(conn)
                    .optional()
            })?;
        Ok(row.map(|(epoch, version, state)| StoredCheckpoint {
            epoch,
            version,
            state: state.map(|b| b.into_inner()),
        }))
    }
}

/// One reactor's row of `reactor_checkpoints`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCheckpoint {
    /// The epoch of the owner that wrote the row or that started from it.
    pub epoch: i64,
    /// The owner's count of the checkpoint. `None`: the row holds none.
    pub version: Option<i64>,
    pub state: Option<Vec<u8>>,
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::StoredCheckpoint;
    use crate::ServiceDal;
    use cloacina::dal::unified::DAL;
    use cloacina::database::Database;

    async fn dal() -> DAL {
        let url = format!(
            "file:reactor_checkpoints_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4().simple()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        DAL::new(db)
    }

    #[tokio::test]
    async fn an_owner_stores_and_starts_again_from_its_own_checkpoint() {
        let dal = dal().await;
        let rows = dal.reactor_checkpoints();
        assert_eq!(rows.get("acme", "rx").await.unwrap(), None);
        // The first start makes the row with no state.
        assert_eq!(rows.start_from("acme", "rx", 1).await.unwrap(), Some(None));
        assert!(rows.store("acme", "rx", 1, 7, vec![1, 2, 3]).await.unwrap());
        assert!(rows.store("acme", "rx", 1, 8, vec![4]).await.unwrap());
        // The agent restarts at the same epoch.
        assert_eq!(
            rows.start_from("acme", "rx", 1).await.unwrap(),
            Some(Some(vec![4]))
        );
        assert_eq!(
            rows.get("acme", "rx").await.unwrap(),
            Some(StoredCheckpoint {
                epoch: 1,
                version: Some(8),
                state: Some(vec![4]),
            })
        );
    }

    /// The fence of CLOACINA-T-1379: after the start of the next owner, the
    /// table refuses a checkpoint of the owner before.
    #[tokio::test]
    async fn a_checkpoint_of_an_older_epoch_is_not_stored_after_the_next_owner_started() {
        let dal = dal().await;
        let rows = dal.reactor_checkpoints();
        assert!(rows.store("acme", "rx", 1, 7, vec![1]).await.unwrap());

        // The owner of epoch 2 starts from what epoch 1 stored.
        assert_eq!(
            rows.start_from("acme", "rx", 2).await.unwrap(),
            Some(Some(vec![1]))
        );
        // The late checkpoint of epoch 1: refused, and the row is as it was.
        assert!(!rows.store("acme", "rx", 1, 8, vec![9]).await.unwrap());
        assert_eq!(
            rows.start_from("acme", "rx", 2).await.unwrap(),
            Some(Some(vec![1]))
        );
        // The new owner stores; the old owner cannot write over it, and its
        // start is refused.
        assert!(rows.store("acme", "rx", 2, 1, vec![2]).await.unwrap());
        assert!(!rows.store("acme", "rx", 1, 9, vec![9]).await.unwrap());
        assert_eq!(rows.start_from("acme", "rx", 1).await.unwrap(), None);
        assert_eq!(
            rows.get("acme", "rx").await.unwrap(),
            Some(StoredCheckpoint {
                epoch: 2,
                version: Some(1),
                state: Some(vec![2]),
            })
        );
    }

    /// The old owner stores a checkpoint before the next owner starts. The
    /// next owner starts from that state. No checkpoint that the call
    /// answers as stored goes missing.
    #[tokio::test]
    async fn the_next_owner_starts_from_a_late_checkpoint_stored_before_its_start() {
        let dal = dal().await;
        let rows = dal.reactor_checkpoints();
        assert_eq!(rows.start_from("acme", "rx", 1).await.unwrap(), Some(None));
        assert!(rows.store("acme", "rx", 1, 1, vec![1]).await.unwrap());
        // The reactor moved to epoch 3 in the global table; the owner of
        // epoch 1 still wrote this one before the new owner's start.
        assert!(rows.store("acme", "rx", 1, 2, vec![2]).await.unwrap());
        assert_eq!(
            rows.start_from("acme", "rx", 3).await.unwrap(),
            Some(Some(vec![2]))
        );
        assert!(!rows.store("acme", "rx", 1, 3, vec![3]).await.unwrap());
    }

    #[tokio::test]
    async fn two_tenants_and_two_reactors_keep_their_checkpoints_apart() {
        let dal = dal().await;
        let rows = dal.reactor_checkpoints();
        assert!(rows.store("acme", "rx", 1, 1, vec![1]).await.unwrap());
        assert!(rows.store("globex", "rx", 5, 1, vec![2]).await.unwrap());
        assert!(rows.store("acme", "ry", 9, 1, vec![3]).await.unwrap());
        assert_eq!(
            rows.start_from("acme", "rx", 1).await.unwrap(),
            Some(Some(vec![1]))
        );
        assert_eq!(
            rows.start_from("globex", "rx", 5).await.unwrap(),
            Some(Some(vec![2]))
        );
        assert_eq!(rows.start_from("acme", "ry", 8).await.unwrap(), None);
    }
}
