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

//! The owner of each reactor that runs on an agent (CLOACINA-T-1317,
//! CLOACINA-A-0024).
//!
//! One row per reactor of a tenant holds the owner agent and an epoch. Every
//! server replica loads every package, so two replicas can try to give one
//! reactor to an agent at the same moment. Each change is one statement with
//! a compare in its filter: [`place`](ReactorAssignmentsDAL::place) compares
//! the epoch, the spec changes compare the spec. The caller whose statement
//! changed the row has the change; the other reads the row again.
//!
//! The fleet runs on Postgres only (CLOACINA-A-0006); the SQLite arms exist
//! for schema parity and tests.

use super::DAL;
use crate::database::schema::unified::reactor_assignments;
use crate::database::universal_types::UniversalTimestamp;
use crate::error::ValidationError;
use diesel::prelude::*;

/// One reactor's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactorAssignment {
    /// `""`: no tenant.
    pub tenant_id: String,
    pub reactor_name: String,
    /// The JSON of the reactor's spec.
    pub spec: String,
    /// The owner agent. `None`: the reactor has no owner now.
    pub agent_id: Option<String>,
    pub epoch: i64,
    /// The outbox row of the start sent to the owner.
    pub start_push_id: Option<i64>,
    /// The spec changed and the reactor was not yet given to an agent with
    /// it.
    pub needs_placement: bool,
}

/// The last report of a reactor's owner (CLOACINA-T-1321).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredReport {
    /// The JSON of the report.
    pub status: String,
    /// When the server stored it.
    pub at: chrono::DateTime<chrono::Utc>,
}

type Row = (
    String,
    String,
    String,
    Option<String>,
    i64,
    Option<i64>,
    i32,
);

fn from_row(row: Row) -> ReactorAssignment {
    ReactorAssignment {
        tenant_id: row.0,
        reactor_name: row.1,
        spec: row.2,
        agent_id: row.3,
        epoch: row.4,
        start_push_id: row.5,
        needs_placement: row.6 != 0,
    }
}

macro_rules! columns {
    () => {
        (
            reactor_assignments::tenant_id,
            reactor_assignments::reactor_name,
            reactor_assignments::spec,
            reactor_assignments::agent_id,
            reactor_assignments::epoch,
            reactor_assignments::start_push_id,
            reactor_assignments::needs_placement,
        )
    };
}

/// Data access layer for the reactor assignments.
#[derive(Clone)]
pub struct ReactorAssignmentsDAL<'a> {
    dal: &'a DAL,
}

impl<'a> ReactorAssignmentsDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    pub async fn get(
        &self,
        tenant_id: &str,
        reactor_name: &str,
    ) -> Result<Option<ReactorAssignment>, ValidationError> {
        let (tenant, reactor) = (tenant_id.to_string(), reactor_name.to_string());
        let row: Option<Row> = crate::interact_on_backend!(self.dal, |conn| {
            reactor_assignments::table
                .filter(reactor_assignments::tenant_id.eq(&tenant))
                .filter(reactor_assignments::reactor_name.eq(&reactor))
                .select(columns!())
                .first(conn)
                .optional()
        })?;
        Ok(row.map(from_row))
    }

    /// Every reactor, by tenant and name.
    pub async fn list(&self) -> Result<Vec<ReactorAssignment>, ValidationError> {
        let rows: Vec<Row> = crate::interact_on_backend!(self.dal, |conn| {
            reactor_assignments::table
                .order((
                    reactor_assignments::tenant_id.asc(),
                    reactor_assignments::reactor_name.asc(),
                ))
                .select(columns!())
                .load(conn)
        })?;
        Ok(rows.into_iter().map(from_row).collect())
    }

    /// Add the reactor with `spec`, no owner and epoch 0. Returns `false`
    /// when the reactor has a row already.
    pub async fn insert_if_absent(
        &self,
        tenant_id: &str,
        reactor_name: &str,
        spec: &str,
    ) -> Result<bool, ValidationError> {
        let (tenant, reactor, spec) = (
            tenant_id.to_string(),
            reactor_name.to_string(),
            spec.to_string(),
        );
        let added: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(reactor_assignments::table)
                .values((
                    reactor_assignments::tenant_id.eq(&tenant),
                    reactor_assignments::reactor_name.eq(&reactor),
                    reactor_assignments::spec.eq(&spec),
                    reactor_assignments::epoch.eq(0i64),
                    reactor_assignments::updated_at.eq(UniversalTimestamp::now()),
                ))
                .on_conflict_do_nothing()
                .execute(conn)
        })?;
        Ok(added == 1)
    }

    /// Change the spec from `old_spec` to `new_spec`. Returns `false` when
    /// the row does not hold `old_spec` (another replica changed it).
    pub async fn update_spec(
        &self,
        tenant_id: &str,
        reactor_name: &str,
        old_spec: &str,
        new_spec: &str,
    ) -> Result<bool, ValidationError> {
        let (tenant, reactor, old, new) = (
            tenant_id.to_string(),
            reactor_name.to_string(),
            old_spec.to_string(),
            new_spec.to_string(),
        );
        let changed: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                reactor_assignments::table
                    .filter(reactor_assignments::tenant_id.eq(&tenant))
                    .filter(reactor_assignments::reactor_name.eq(&reactor))
                    .filter(reactor_assignments::spec.eq(&old)),
            )
            .set((
                reactor_assignments::spec.eq(&new),
                reactor_assignments::needs_placement.eq(1),
                reactor_assignments::updated_at.eq(UniversalTimestamp::now()),
            ))
            .execute(conn)
        })?;
        Ok(changed == 1)
    }

    /// Give the reactor to `agent_id` (`None`: to no agent) and raise its
    /// epoch by one, when its epoch is still `expected_epoch` and its spec
    /// is still `expected_spec`. This is the one statement that decides the
    /// owner: of two callers that read the same row, one gets `true`. The
    /// new epoch is `expected_epoch + 1`. A caller that read an older spec
    /// gets `false`, so a start is never sent with a spec the row has left.
    pub async fn place(
        &self,
        tenant_id: &str,
        reactor_name: &str,
        expected_epoch: i64,
        expected_spec: &str,
        agent_id: Option<&str>,
    ) -> Result<bool, ValidationError> {
        let (tenant, reactor, spec, agent) = (
            tenant_id.to_string(),
            reactor_name.to_string(),
            expected_spec.to_string(),
            agent_id.map(str::to_string),
        );
        let now = UniversalTimestamp::now();
        let changed: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                reactor_assignments::table
                    .filter(reactor_assignments::tenant_id.eq(&tenant))
                    .filter(reactor_assignments::reactor_name.eq(&reactor))
                    .filter(reactor_assignments::epoch.eq(expected_epoch))
                    .filter(reactor_assignments::spec.eq(&spec)),
            )
            .set((
                reactor_assignments::needs_placement.eq(0),
                reactor_assignments::agent_id.eq(&agent),
                reactor_assignments::epoch.eq(expected_epoch + 1),
                reactor_assignments::start_push_id.eq(None::<i64>),
                // CLOACINA-T-1321: the report of the owner before is not
                // the new owner's.
                reactor_assignments::status.eq(None::<String>),
                reactor_assignments::status_at.eq(None::<UniversalTimestamp>),
                reactor_assignments::assigned_at.eq(Some(now)),
                reactor_assignments::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(changed == 1)
    }

    /// Store the owner's checkpoint (CLOACINA-T-1319), when `agent_id` is
    /// still the owner at `epoch`. One statement: the compare and the write
    /// are on the same row, so a checkpoint of an owner that lost the
    /// reactor is never stored after the takeover. Returns `false` for such
    /// a checkpoint (a stale epoch, or another owner).
    pub async fn store_checkpoint(
        &self,
        tenant_id: &str,
        reactor_name: &str,
        agent_id: &str,
        epoch: i64,
        version: i64,
        state: Vec<u8>,
    ) -> Result<bool, ValidationError> {
        let (tenant, reactor, agent) = (
            tenant_id.to_string(),
            reactor_name.to_string(),
            agent_id.to_string(),
        );
        let state = crate::database::universal_types::UniversalBinary::from(state);
        let stored: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                reactor_assignments::table
                    .filter(reactor_assignments::tenant_id.eq(&tenant))
                    .filter(reactor_assignments::reactor_name.eq(&reactor))
                    .filter(reactor_assignments::agent_id.eq(&agent))
                    .filter(reactor_assignments::epoch.eq(epoch)),
            )
            .set((
                reactor_assignments::checkpoint.eq(Some(state.clone())),
                reactor_assignments::checkpoint_version.eq(Some(version)),
                reactor_assignments::checkpoint_at.eq(Some(UniversalTimestamp::now())),
            ))
            .execute(conn)
        })?;
        Ok(stored == 1)
    }

    /// The last stored checkpoint of the reactor, for its owner `agent_id`
    /// at `epoch`. `None`: that agent is not the owner at that epoch.
    /// `Some(None)`: the owner, and no checkpoint is stored yet.
    pub async fn load_checkpoint(
        &self,
        tenant_id: &str,
        reactor_name: &str,
        agent_id: &str,
        epoch: i64,
    ) -> Result<Option<Option<Vec<u8>>>, ValidationError> {
        let (tenant, reactor, agent) = (
            tenant_id.to_string(),
            reactor_name.to_string(),
            agent_id.to_string(),
        );
        let row: Option<Option<crate::database::universal_types::UniversalBinary>> =
            crate::interact_on_backend!(self.dal, |conn| {
                reactor_assignments::table
                    .filter(reactor_assignments::tenant_id.eq(&tenant))
                    .filter(reactor_assignments::reactor_name.eq(&reactor))
                    .filter(reactor_assignments::agent_id.eq(&agent))
                    .filter(reactor_assignments::epoch.eq(epoch))
                    .select(reactor_assignments::checkpoint)
                    .first(conn)
                    .optional()
            })?;
        Ok(row.map(|state| state.map(|b| b.into_inner())))
    }

    /// Keep the owner's report of the reactor (CLOACINA-T-1321), when
    /// `agent_id` is still the owner at `epoch`. Returns `false` for a
    /// report of an agent that is not.
    pub async fn store_status(
        &self,
        tenant_id: &str,
        reactor_name: &str,
        agent_id: &str,
        epoch: i64,
        status: &str,
    ) -> Result<bool, ValidationError> {
        let (tenant, reactor, agent, status) = (
            tenant_id.to_string(),
            reactor_name.to_string(),
            agent_id.to_string(),
            status.to_string(),
        );
        let stored: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                reactor_assignments::table
                    .filter(reactor_assignments::tenant_id.eq(&tenant))
                    .filter(reactor_assignments::reactor_name.eq(&reactor))
                    .filter(reactor_assignments::agent_id.eq(&agent))
                    .filter(reactor_assignments::epoch.eq(epoch)),
            )
            .set((
                reactor_assignments::status.eq(Some(status.clone())),
                reactor_assignments::status_at.eq(Some(UniversalTimestamp::now())),
            ))
            .execute(conn)
        })?;
        Ok(stored == 1)
    }

    /// Every reactor with the last report of its owner and the time the
    /// server stored it, by tenant and name. A reactor has no report from
    /// the moment it is given to an owner until that owner sends one.
    pub async fn list_with_status(
        &self,
    ) -> Result<Vec<(ReactorAssignment, Option<StoredReport>)>, ValidationError> {
        type WithStatus = (
            String,
            String,
            String,
            Option<String>,
            i64,
            Option<i64>,
            i32,
            Option<String>,
            Option<UniversalTimestamp>,
        );
        let rows: Vec<WithStatus> = crate::interact_on_backend!(self.dal, |conn| {
            reactor_assignments::table
                .order((
                    reactor_assignments::tenant_id.asc(),
                    reactor_assignments::reactor_name.asc(),
                ))
                .select((
                    reactor_assignments::tenant_id,
                    reactor_assignments::reactor_name,
                    reactor_assignments::spec,
                    reactor_assignments::agent_id,
                    reactor_assignments::epoch,
                    reactor_assignments::start_push_id,
                    reactor_assignments::needs_placement,
                    reactor_assignments::status,
                    reactor_assignments::status_at,
                ))
                .load(conn)
        })?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let report = match (r.7, r.8) {
                    (Some(status), Some(at)) => Some(StoredReport {
                        status,
                        at: at.into_inner(),
                    }),
                    _ => None,
                };
                (from_row((r.0, r.1, r.2, r.3, r.4, r.5, r.6)), report)
            })
            .collect())
    }

    /// Record the outbox row of the start of `epoch`. Returns `false` when
    /// the reactor has moved on from that epoch.
    pub async fn set_start_push(
        &self,
        tenant_id: &str,
        reactor_name: &str,
        epoch: i64,
        push_id: i64,
    ) -> Result<bool, ValidationError> {
        let (tenant, reactor) = (tenant_id.to_string(), reactor_name.to_string());
        let changed: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                reactor_assignments::table
                    .filter(reactor_assignments::tenant_id.eq(&tenant))
                    .filter(reactor_assignments::reactor_name.eq(&reactor))
                    .filter(reactor_assignments::epoch.eq(epoch)),
            )
            .set(reactor_assignments::start_push_id.eq(Some(push_id)))
            .execute(conn)
        })?;
        Ok(changed == 1)
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use crate::dal::unified::DAL;
    use crate::database::Database;

    async fn dal() -> DAL {
        let url = format!(
            "file:reactor_assignments_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4().simple()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        DAL::new(db)
    }

    #[tokio::test]
    async fn of_two_placements_at_one_epoch_one_wins() {
        let dal = dal().await;
        let rows = dal.reactor_assignments();
        assert!(rows.insert_if_absent("acme", "rx", "{}").await.unwrap());
        assert!(!rows.insert_if_absent("acme", "rx", "{}").await.unwrap());
        assert!(
            rows.get("acme", "rx")
                .await
                .unwrap()
                .unwrap()
                .needs_placement
        );

        assert!(
            rows.place("acme", "rx", 0, "{}", Some("agent-a"))
                .await
                .unwrap()
        );
        // The second caller read epoch 0 too.
        assert!(
            !rows
                .place("acme", "rx", 0, "{}", Some("agent-b"))
                .await
                .unwrap()
        );
        let row = rows.get("acme", "rx").await.unwrap().unwrap();
        assert_eq!(row.agent_id.as_deref(), Some("agent-a"));
        assert_eq!((row.epoch, row.needs_placement), (1, false));

        // A takeover raises the epoch and clears the start of the old one.
        assert!(rows.set_start_push("acme", "rx", 1, 41).await.unwrap());
        assert!(
            rows.place("acme", "rx", 1, "{}", Some("agent-b"))
                .await
                .unwrap()
        );
        assert!(!rows.set_start_push("acme", "rx", 1, 42).await.unwrap());
        let row = rows.get("acme", "rx").await.unwrap().unwrap();
        assert_eq!(row.agent_id.as_deref(), Some("agent-b"));
        assert_eq!((row.epoch, row.start_push_id), (2, None));
    }

    #[tokio::test]
    async fn only_the_owner_at_the_current_epoch_stores_a_checkpoint() {
        let dal = dal().await;
        let rows = dal.reactor_assignments();
        rows.insert_if_absent("acme", "rx", "{}").await.unwrap();
        assert!(
            rows.place("acme", "rx", 0, "{}", Some("agent-a"))
                .await
                .unwrap()
        );
        assert_eq!(
            rows.load_checkpoint("acme", "rx", "agent-a", 1)
                .await
                .unwrap(),
            Some(None)
        );
        assert!(
            rows.store_checkpoint("acme", "rx", "agent-a", 1, 7, vec![1, 2, 3])
                .await
                .unwrap()
        );

        // The reactor moves. The new owner starts from the stored
        // checkpoint; the old owner's late checkpoint is refused, and so is
        // its read.
        assert!(
            rows.place("acme", "rx", 1, "{}", Some("agent-b"))
                .await
                .unwrap()
        );
        assert_eq!(
            rows.load_checkpoint("acme", "rx", "agent-b", 2)
                .await
                .unwrap(),
            Some(Some(vec![1, 2, 3]))
        );
        assert!(
            !rows
                .store_checkpoint("acme", "rx", "agent-a", 1, 8, vec![9])
                .await
                .unwrap()
        );
        assert!(
            !rows
                .store_checkpoint("acme", "rx", "agent-a", 2, 8, vec![9])
                .await
                .unwrap()
        );
        assert_eq!(
            rows.load_checkpoint("acme", "rx", "agent-a", 1)
                .await
                .unwrap(),
            None
        );
        assert!(
            rows.store_checkpoint("acme", "rx", "agent-b", 2, 1, vec![4])
                .await
                .unwrap()
        );
        assert_eq!(
            rows.load_checkpoint("acme", "rx", "agent-b", 2)
                .await
                .unwrap(),
            Some(Some(vec![4]))
        );
    }

    #[tokio::test]
    async fn two_tenants_keep_one_reactor_name_apart() {
        let dal = dal().await;
        let rows = dal.reactor_assignments();
        assert!(rows.insert_if_absent("acme", "rx", "a").await.unwrap());
        assert!(rows.insert_if_absent("globex", "rx", "b").await.unwrap());
        assert!(
            rows.place("acme", "rx", 0, "a", Some("agent-a"))
                .await
                .unwrap()
        );
        let other = rows.get("globex", "rx").await.unwrap().unwrap();
        assert_eq!((other.agent_id, other.epoch), (None, 0));
        assert_eq!(rows.list().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_spec_changes_only_from_the_spec_the_caller_read() {
        let dal = dal().await;
        let rows = dal.reactor_assignments();
        rows.insert_if_absent("", "rx", "one").await.unwrap();
        assert!(
            rows.place("", "rx", 0, "one", Some("agent-a"))
                .await
                .unwrap()
        );
        assert!(rows.update_spec("", "rx", "one", "two").await.unwrap());
        assert!(!rows.update_spec("", "rx", "one", "three").await.unwrap());
        // The change of the spec asks for a new placement, and a caller
        // that read the old spec cannot place the reactor.
        let row = rows.get("", "rx").await.unwrap().unwrap();
        assert!(row.needs_placement);
        assert!(
            !rows
                .place("", "rx", 1, "one", Some("agent-a"))
                .await
                .unwrap()
        );
        assert!(
            rows.place("", "rx", 1, "two", Some("agent-a"))
                .await
                .unwrap()
        );
        assert_eq!(rows.get("", "rx").await.unwrap().unwrap().epoch, 2);
    }

    /// CLOACINA-T-1321: the list gives the time of each report, and a
    /// reactor that is given to a new owner has no report until that owner
    /// sends one.
    #[tokio::test]
    async fn a_report_has_its_time_and_does_not_outlive_its_owner() {
        let dal = dal().await;
        let rows = dal.reactor_assignments();
        rows.insert_if_absent("acme", "rx", "{}").await.unwrap();
        rows.place("acme", "rx", 0, "{}", Some("agent-a"))
            .await
            .unwrap();
        let listed = rows.list_with_status().await.unwrap();
        assert_eq!((listed.len(), listed[0].1.clone()), (1, None));

        let before = chrono::Utc::now() - chrono::Duration::seconds(1);
        assert!(
            rows.store_status("acme", "rx", "agent-a", 1, "report-a")
                .await
                .unwrap()
        );
        let listed = rows.list_with_status().await.unwrap();
        let report = listed[0].1.clone().expect("the report is listed");
        assert_eq!(report.status, "report-a");
        assert!(
            report.at >= before && report.at <= chrono::Utc::now() + chrono::Duration::seconds(1),
            "the report has the time it was stored: {:?}",
            report.at
        );

        // The reactor moves: the report of the owner before is gone.
        rows.place("acme", "rx", 1, "{}", Some("agent-b"))
            .await
            .unwrap();
        let listed = rows.list_with_status().await.unwrap();
        assert_eq!(listed[0].0.agent_id.as_deref(), Some("agent-b"));
        assert_eq!(listed[0].1, None, "no report of the new owner yet");
    }
}
