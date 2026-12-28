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

//! The replica that owns a reactor, through one long-lived advisory lock
//! session (CLOACINA-A-0012). A server on Postgres opens this session at
//! start. Only a server with single trust runs reactors in its process, so
//! only that server claims reactors with it (CLOACINA-A-0025). On a server
//! with agents, the owner of a reactor is an agent with an epoch
//! (CLOACINA-A-0024).
//!
//! # The shape, and why it differs from the fleet control loop
//!
//! `cloacina_server_fleet::autoscaler::leader` takes an advisory lock, does the work
//! of one tick, and unlocks. It holds one pooled connection for that short
//! time. A reactor owner does not work in ticks: a replica owns a reactor for
//! as long as it runs it. The fleet pattern for each reactor would hold one
//! pooled connection per owned reactor for the life of the process. As the
//! count of reactors grows, the pool runs out of connections.
//!
//! So each replica holds **one dedicated connection**, the *ownership
//! session*, which carries ALL the reactor locks of that replica. A Postgres
//! session can hold many advisory locks, so the connection cost is O(1) in
//! the count of reactors. If the replica dies, the session ends. Postgres then
//! releases all its reactor locks at once, which is the failover that we
//! want.
//!
//! **Operator note:** this keeps one connection of the pool for each replica,
//! for good. Size the pool for it (maintainer decision 2026-08-16: take one
//! connection and document it; do not raise the default).
//!
//! # Why there is a liveness check, although a session holds the locks
//!
//! CLOACINA-A-0012 says that session locks need "no lease/heartbeat
//! bookkeeping", because Postgres releases the locks of a replica that
//! crashes. That is true for *failover*, but it is NOT sufficient here. A
//! long-held owner has a failure that the fleet loop cannot have:
//!
//! > The ownership connection drops (network blip, PgBouncer recycle, database
//! > restart) while the replica keeps running. Postgres releases every lock the
//! > session held. Another replica legitimately claims the reactor. **The
//! > original replica never notices and keeps running it too.** Two replicas,
//! > one reactor, no error raised anywhere.
//!
//! The fleet loop is safe because it takes its lock again at each tick. A
//! dropped connection only means that it stops as leader. A replica that only
//! *assumes* its ownership, and does not take it again, must check it. If
//! not, the split brain that this module must prevent comes back.
//!
//! So `OwnershipSession::verify_owned` checks the locks that this replica
//! believes it holds. This check DETECTS a loss and does not renew a lease. It
//! has no TTL, no clock assumption and no record row. Postgres stays the one
//! source of truth: the check only asks it if what we believe is still true.
//! On a loss, a caller must stop the reactors that it lost before it claims
//! them again. See the contract of `OwnershipSession::verify_owned`.

use std::collections::HashSet;

use crate::reactor::lock_key::reactor_lock_key;

/// A reactor, as the owner sees it: the tenant scope of the reactor (`None`
/// for no tenant, or the admin) and its name.
///
/// `ComputationGraphScheduler` keys its `reactors` map in the same way. So a
/// claim and the reactor in process that it guards always agree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReactorId {
    /// The tenant of the reactor, or `None` for no tenant or the admin.
    pub tenant: Option<String>,
    /// The name of the reactor.
    pub name: String,
}

impl ReactorId {
    /// Makes an id from a tenant and a reactor name.
    pub fn new(tenant: Option<impl Into<String>>, name: impl Into<String>) -> Self {
        Self {
            tenant: tenant.map(Into::into),
            name: name.into(),
        }
    }

    /// The advisory lock key of this reactor, for the whole database.
    pub fn lock_key(&self) -> i64 {
        reactor_lock_key(self.tenant.as_deref(), &self.name)
    }
}

// `ReactorId` and `TenantKey` are the same `(tenant, name)` pair. Conversions
// rather than a parallel type: `TenantKey`'s own docs warn that a deployment
// must never have "two spellings of the same scope", and an ownership claim
// keyed differently from the scheduler's `reactors` map is precisely that —
// it would take a lock for one reactor while guarding another.
impl From<&crate::TenantKey> for ReactorId {
    fn from(k: &crate::TenantKey) -> Self {
        Self {
            tenant: k.tenant_id.clone(),
            name: k.name.clone(),
        }
    }
}

impl From<&ReactorId> for crate::TenantKey {
    fn from(id: &ReactorId) -> Self {
        Self {
            tenant_id: id.tenant.clone(),
            name: id.name.clone(),
        }
    }
}

/// What a liveness check found. It is not a bool on purpose. "We lost some
/// locks" and "the check could not run" are two different conditions. If a
/// replica mixes them up, it stops healthy reactors for no reason, or it runs
/// reactors that it does not own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnershipCheck {
    /// This session still holds the lock of each reactor that it believes it
    /// owns.
    AllHeld,
    /// This replica does not own these reactors any more. The caller MUST stop
    /// them in its process before it claims them again. Another replica can
    /// already run them.
    Lost(Vec<ReactorId>),
    /// The check did not finish (the connection is down, or the query
    /// failed). The caller must take this as *unknown*, not as healthy. A
    /// session that cannot reach Postgres cannot know if it still holds
    /// anything.
    Indeterminate(String),
}

/// The reactors that this replica believes it owns.
///
/// The database is the source of truth. This set is only what we *believe*.
/// [`OwnershipCheck`] exists because the belief and the truth can differ.
#[derive(Debug, Default)]
pub struct OwnershipState {
    held: HashSet<ReactorId>,
}

impl OwnershipState {
    /// Makes an empty state that owns no reactor.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a successful claim.
    pub fn record_claimed(&mut self, id: ReactorId) {
        self.held.insert(id);
    }

    /// Forgets a reactor, after a release or after a liveness check reported
    /// it lost.
    pub fn record_released(&mut self, id: &ReactorId) {
        self.held.remove(id);
    }

    #[cfg(test)]
    pub(crate) fn believes_owned(&self, id: &ReactorId) -> bool {
        self.held.contains(id)
    }

    /// The reactors that this replica believes it owns.
    pub fn owned(&self) -> impl Iterator<Item = &ReactorId> {
        self.held.iter()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.held.len()
    }

    /// Whether this replica believes it owns no reactor.
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Gives the reactors that we believe we own but do not, from the keys
    /// that Postgres says this session still holds.
    ///
    /// It is a pure function. So a test can check, with no database, the
    /// logic that decides which reactors stop.
    pub fn diff_against_held_keys(&self, held_keys: &HashSet<i64>) -> Vec<ReactorId> {
        let mut lost: Vec<ReactorId> = self
            .held
            .iter()
            .filter(|id| !held_keys.contains(&id.lock_key()))
            .cloned()
            .collect();
        // Deterministic order so logs and tests do not depend on HashSet
        // iteration order.
        lost.sort_by(|a, b| (&a.tenant, &a.name).cmp(&(&b.tenant, &b.name)));
        lost
    }
}

/// The ownership calls that the scheduler needs, with no tie to Postgres.
///
/// The scheduler holds an `Option<Arc<dyn ReactorOwnership>>`. **`None` is
/// for embedded use, one replica, or SQLite. It MUST behave as before this
/// feature:** no claim, no check, no change of behaviour. CLOACINA-A-0012
/// requires that embedded use and one replica stay identical, byte for byte.
/// The only sure way is that those deployments run none of this code.
///
/// It is a trait and not the type `OwnershipSession`. So the scheduler does
/// not need the `postgres` feature. Also, a test can use a fake for the claim
/// and loss paths, with no live database. You cannot make coordination faults
/// occur when you want on a real cluster.
#[async_trait::async_trait]
pub trait ReactorOwnership: Send + Sync {
    /// Tries to take ownership. `Ok(false)` means that another replica owns
    /// the reactor. That is a usual result, not an error.
    async fn claim(&self, id: &ReactorId) -> Result<bool, String>;

    /// Gives up ownership, on a usual unload.
    async fn release(&self, id: &ReactorId) -> Result<(), String>;

    /// Checks each reactor that this replica believes it owns.
    async fn verify(&self) -> OwnershipCheck;

    /// What this replica now believes it owns.
    async fn believed_owned(&self) -> Vec<ReactorId>;
}

/// What the watchdog tells a caller to do after one liveness check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchdogAction {
    /// The check confirms ownership, or the replica owns nothing. Continue.
    Continue,
    /// We do not own these reactors any more. Stop them in this process.
    StopReactors(Vec<ReactorId>),
    /// The checks failed for too long. Stop all that we believed we owned, and
    /// take it as lost. [`OwnershipWatchdog`] says why this is the safe
    /// choice.
    StopAllPresumedLost(Vec<ReactorId>),
}

/// Turns a series of [`OwnershipCheck`]s into decisions.
///
/// The hard case is [`OwnershipCheck::Indeterminate`]. The ADR amendment
/// leaves it as a policy question on purpose. Both simple answers are wrong:
///
/// * **Take it as healthy:** a replica cut off from Postgres runs its reactors
///   for ever. But a cut connection is what ENDS the ownership session.
///   Postgres releases the locks when that connection drops, and another
///   replica correctly takes over. This is the worst split brain: it does not
///   end, and nobody sees it.
/// * **Take it as a loss at once:** one dropped query, or one restart of the
///   connection pool, stops healthy reactors for no reason. Reactors would
///   stop and start on usual short errors.
///
/// So the watchdog accepts an unknown result, but only for a limited count of
/// checks in a row. Past that limit, it presumes a loss and stops. The longer
/// the checks fail, the more likely it is that our session ended and another
/// replica owns these reactors. A stop is the safe failure: a new
/// claim recovers a stopped reactor. Two live reactors process each event
/// twice, and nothing reports it.
#[derive(Debug)]
pub struct OwnershipWatchdog {
    consecutive_indeterminate: u32,
    max_indeterminate: u32,
}

impl OwnershipWatchdog {
    /// `max_indeterminate` is the count of unknown checks in a row that the
    /// watchdog accepts before it presumes a loss. The value is at least 1.
    /// The watchdog changes 0 to 1, so a bad setting cannot stop reactors on
    /// each short error.
    pub fn new(max_indeterminate: u32) -> Self {
        Self {
            consecutive_indeterminate: 0,
            max_indeterminate: max_indeterminate.max(1),
        }
    }

    /// The count of unknown checks in a row so far.
    pub fn consecutive_indeterminate(&self) -> u32 {
        self.consecutive_indeterminate
    }

    /// Takes the result of one check and gives the action to take.
    ///
    /// `believed_owned` is what we must stop if we presume a total loss.
    pub fn observe(
        &mut self,
        check: OwnershipCheck,
        believed_owned: &[ReactorId],
    ) -> WatchdogAction {
        match check {
            OwnershipCheck::AllHeld => {
                // A successful verification clears the streak — transient
                // failures must not accumulate across healthy checks.
                self.consecutive_indeterminate = 0;
                WatchdogAction::Continue
            }
            OwnershipCheck::Lost(lost) => {
                // We got a definitive answer, so the streak is irrelevant.
                self.consecutive_indeterminate = 0;
                WatchdogAction::StopReactors(lost)
            }
            OwnershipCheck::Indeterminate(_) => {
                self.consecutive_indeterminate += 1;
                if self.consecutive_indeterminate >= self.max_indeterminate {
                    WatchdogAction::StopAllPresumedLost(believed_owned.to_vec())
                } else {
                    WatchdogAction::Continue
                }
            }
        }
    }
}

/// The SQL that asks Postgres which advisory locks the CURRENT session holds.
///
/// `pg_locks.pid = pg_backend_pid()` limits the query to this session. That
/// is the purpose: the lock of another replica must NOT read as "we still own
/// it". The query joins the 64-bit key again from the `classid` and `objid`
/// columns. `reactor_lock_key` and `advisory_lock_parts` of the k8s-leader
/// lane do the same split, on the test side.
#[cfg(any(test, feature = "postgres"))]
pub(crate) const SESSION_HELD_LOCKS_SQL: &str = "SELECT (classid::bigint << 32) | objid::bigint AS key \
     FROM pg_locks \
     WHERE locktype = 'advisory' AND objsubid = 1 AND granted AND pid = pg_backend_pid()";

#[cfg(feature = "postgres")]
mod session {
    use super::*;
    use deadpool_diesel::postgres::Manager as PgManager;
    use tracing::warn;

    #[derive(diesel::QueryableByName)]
    struct AdvisoryLockRow {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        locked: bool,
    }

    #[derive(diesel::QueryableByName)]
    struct HeldKeyRow {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        key: i64,
    }

    /// The ownership session of a replica: ONE pooled connection that carries
    /// all the reactor advisory locks of this replica.
    ///
    /// A drop of this value gives the connection back to the pool. That ends
    /// the session and releases each lock. So it must live longer than the
    /// reactors that it guards.
    pub struct OwnershipSession {
        conn: deadpool::managed::Object<PgManager>,
        state: OwnershipState,
    }

    impl OwnershipSession {
        /// Takes the dedicated connection. This keeps one connection for each
        /// replica, for the life of the process. See the module doc on the
        /// pool size.
        ///
        /// # Errors
        /// Returns the pool error when the pool cannot give a Postgres connection.
        pub async fn connect(
            db: &crate::database::Database,
        ) -> Result<Self, deadpool::managed::PoolError<deadpool_diesel::Error>> {
            Ok(Self {
                conn: db.get_postgres_connection().await?,
                state: OwnershipState::new(),
            })
        }

        pub(crate) fn state(&self) -> &OwnershipState {
            &self.state
        }

        /// Tries to claim `id`. `Ok(false)` means that another replica owns it.
        /// That is a usual result, not an error.
        ///
        /// The session must NOT record a failed claim as owned. That is the
        /// difference between "we did not get it" and the belief that we did.
        pub(crate) async fn claim(&mut self, id: &ReactorId) -> Result<bool, String> {
            let sql = format!("SELECT pg_try_advisory_lock({}) AS locked", id.lock_key());
            let acquired = self.run_lock_sql(sql).await?;
            if acquired {
                self.state.record_claimed(id.clone());
            }
            Ok(acquired)
        }

        /// Releases `id`, and forgets it in this process whatever Postgres
        /// says.
        ///
        /// If the unlock gives false, this session did not hold the lock. So we
        /// had lost it already, and the belief that we own it is the dangerous
        /// choice. The session logs a warning and forgets it in both cases.
        pub(crate) async fn release(&mut self, id: &ReactorId) -> Result<(), String> {
            let sql = format!("SELECT pg_advisory_unlock({}) AS locked", id.lock_key());
            let released = self.run_lock_sql(sql).await;
            self.state.record_released(id);
            match released {
                Ok(true) => Ok(()),
                Ok(false) => {
                    warn!(
                        reactor = %id.name,
                        tenant = ?id.tenant,
                        "pg_advisory_unlock returned false — ownership had already been lost; \
                         forgetting it locally"
                    );
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }

        /// Checks that Postgres still reports each lock that we believe we
        /// hold.
        ///
        /// The module doc says why this check exists. On
        /// [`OwnershipCheck::Lost`], the caller MUST stop those reactors in its
        /// process BEFORE it claims them again. Another replica can already
        /// run them.
        ///
        /// [`OwnershipCheck::Indeterminate`] is NOT a pass. A session that
        /// cannot reach Postgres does not know what it holds. If a replica that
        /// is cut off takes that as healthy, it runs reactors that it does not
        /// own.
        pub(crate) async fn verify_owned(&mut self) -> OwnershipCheck {
            if self.state.is_empty() {
                return OwnershipCheck::AllHeld;
            }

            let rows = self
                .conn
                .interact(|conn| {
                    use diesel::RunQueryDsl;
                    diesel::sql_query(SESSION_HELD_LOCKS_SQL).load::<HeldKeyRow>(conn)
                })
                .await;

            let held: HashSet<i64> = match rows {
                Ok(Ok(rows)) => rows.into_iter().map(|r| r.key).collect(),
                Ok(Err(e)) => return OwnershipCheck::Indeterminate(format!("query failed: {e}")),
                Err(e) => return OwnershipCheck::Indeterminate(format!("interact failed: {e}")),
            };

            let lost = self.state.diff_against_held_keys(&held);
            if lost.is_empty() {
                OwnershipCheck::AllHeld
            } else {
                // Forget them immediately: from here on we must not believe we
                // own these, whatever the caller does about stopping them.
                for id in &lost {
                    self.state.record_released(id);
                }
                OwnershipCheck::Lost(lost)
            }
        }

        async fn run_lock_sql(&self, sql: String) -> Result<bool, String> {
            match self
                .conn
                .interact(move |conn| {
                    use diesel::RunQueryDsl;
                    diesel::sql_query(sql).get_result::<AdvisoryLockRow>(conn)
                })
                .await
            {
                Ok(Ok(row)) => Ok(row.locked),
                Ok(Err(e)) => Err(format!("advisory lock query failed: {e}")),
                Err(e) => Err(format!("interact failed: {e}")),
            }
        }
    }
}

#[cfg(feature = "postgres")]
pub use session::OwnershipSession;

/// [`ReactorOwnership`] over an [`OwnershipSession`].
///
/// The session needs `&mut self`, because it changes the set of reactors that
/// it believes it owns, and it uses one connection. The trait takes `&self`,
/// so the scheduler can hold it in an `Arc`. A `tokio::Mutex` joins the two.
///
/// The mutex runs one ownership call at a time, and that is necessary. Claim,
/// release and verify each read and change the same set, on the same
/// connection. If they overlap, a verify can see half of a claim. It then
/// stops a reactor that the replica took a moment before.
#[cfg(feature = "postgres")]
pub struct PostgresOwnership {
    session: tokio::sync::Mutex<OwnershipSession>,
    /// The publication of the owner address (CLOACINA-A-0012 amendment 3).
    /// `None` when this replica has no advertised address, for example when
    /// the chart has `reactorAffinity` off. Then claims work as before, and an
    /// inject that misses the owner goes through the outbox.
    publication: Option<AddressPublication>,
}

/// What the replica needs to publish and remove its owner address rows.
#[cfg(feature = "postgres")]
pub struct AddressPublication {
    /// The DAL that writes the owner address rows.
    pub dal: crate::dal::unified::DAL,
    /// The address at which other replicas can reach this replica
    /// (`CLOACINA_ADVERTISED_ADDRESS`).
    pub advertised_address: String,
}

#[cfg(feature = "postgres")]
impl PostgresOwnership {
    /// Makes an ownership on `session`, with no address publication.
    pub fn new(session: OwnershipSession) -> Self {
        Self {
            session: tokio::sync::Mutex::new(session),
            publication: None,
        }
    }

    /// Turns on the publication of the owner address, for edge routing.
    pub fn with_publication(mut self, publication: AddressPublication) -> Self {
        self.publication = Some(publication);
        self
    }

    /// Makes `change` on the owner address row of `id`, if this replica
    /// publishes its address.
    ///
    /// The call logs a failure and does not return it. The claim is what makes
    /// this replica the owner. The address row is only a HINT, and a failed
    /// hint must not undo the claim. Without the row, an inject uses the
    /// outbox: slow, but correct.
    async fn change_address(&self, id: &ReactorId, change: AddressChange) {
        let Some(p) = self.publication.as_ref() else {
            return;
        };
        let addresses = p.dal.reactor_owner_addresses();
        let (tenant, name, address) = (id.tenant.as_deref(), &id.name, &p.advertised_address);
        let (result, failure) = match change {
            AddressChange::Publish => (
                addresses.publish(tenant, name, address).await,
                "failed to publish owner address (injects will use the outbox fallback)",
            ),
            AddressChange::Retract => (
                addresses.remove_if_ours(tenant, name, address).await,
                "failed to retract owner address (a stale hint remains; costs a wasted redirect)",
            ),
        };
        if let Err(e) = result {
            tracing::warn!(reactor = %id.name, tenant = ?id.tenant, "{failure}: {e}");
        }
    }
}

/// A change of the owner address row of a reactor.
#[cfg(feature = "postgres")]
#[derive(Debug, Clone, Copy)]
enum AddressChange {
    /// Publishes the address, after a WON claim.
    Publish,
    /// Removes the address, on a release or a detected loss. It uses
    /// `remove_if_ours`, so a late removal never deletes the row of the next
    /// owner.
    Retract,
}

#[cfg(feature = "postgres")]
#[async_trait::async_trait]
impl ReactorOwnership for PostgresOwnership {
    async fn claim(&self, id: &ReactorId) -> Result<bool, String> {
        let won = self.session.lock().await.claim(id).await?;
        if won {
            // AFTER the lock, never before: the row must only ever describe a
            // claim that actually succeeded.
            self.change_address(id, AddressChange::Publish).await;
        }
        Ok(won)
    }

    async fn release(&self, id: &ReactorId) -> Result<(), String> {
        // Retract BEFORE the unlock: between unlock and retract another replica
        // could claim and publish, and our late retraction would then race its
        // publish. `remove_if_ours` makes that race harmless, but ordering this
        // way makes it rare instead of routine.
        self.change_address(id, AddressChange::Retract).await;
        self.session.lock().await.release(id).await
    }

    async fn verify(&self) -> OwnershipCheck {
        let check = self.session.lock().await.verify_owned().await;
        if let OwnershipCheck::Lost(lost) = &check {
            // We no longer own these, so our address rows for them are lies.
            // The new owner has likely already overwritten them (publish is
            // delete+insert), in which case remove_if_ours deletes nothing —
            // which is exactly right.
            for id in lost {
                self.change_address(id, AddressChange::Retract).await;
            }
        }
        check
    }

    async fn believed_owned(&self) -> Vec<ReactorId> {
        self.session.lock().await.state().owned().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(tenant: Option<&str>, name: &str) -> ReactorId {
        ReactorId::new(tenant, name)
    }

    #[test]
    fn believed_ownership_tracks_claim_and_release() {
        let mut state = OwnershipState::new();
        let a = id(Some("t1"), "r1");
        assert!(!state.believes_owned(&a));

        state.record_claimed(a.clone());
        assert!(state.believes_owned(&a));
        assert_eq!(state.len(), 1);

        state.record_released(&a);
        assert!(!state.believes_owned(&a));
        assert!(state.is_empty());
    }

    #[test]
    fn diff_reports_nothing_lost_when_all_keys_still_held() {
        let mut state = OwnershipState::new();
        let a = id(Some("t1"), "r1");
        let b = id(Some("t2"), "r1");
        state.record_claimed(a.clone());
        state.record_claimed(b.clone());

        let held: HashSet<i64> = [a.lock_key(), b.lock_key()].into_iter().collect();
        assert!(state.diff_against_held_keys(&held).is_empty());
    }

    /// The failure that this module exists for: the session lost its locks,
    /// and the replica still believed that it owned them.
    #[test]
    fn diff_reports_reactors_whose_locks_vanished() {
        let mut state = OwnershipState::new();
        let a = id(Some("t1"), "r1");
        let b = id(Some("t2"), "r1");
        state.record_claimed(a.clone());
        state.record_claimed(b.clone());

        // Postgres reports only `a` — `b`'s lock is gone.
        let held: HashSet<i64> = [a.lock_key()].into_iter().collect();
        assert_eq!(state.diff_against_held_keys(&held), vec![b]);
    }

    /// A session that lost all its locks must report EVERY reactor as lost. It
    /// must not report none.
    #[test]
    fn diff_reports_everything_lost_when_session_holds_nothing() {
        let mut state = OwnershipState::new();
        let a = id(Some("t1"), "r1");
        let b = id(None, "r2");
        state.record_claimed(a.clone());
        state.record_claimed(b.clone());

        let lost = state.diff_against_held_keys(&HashSet::new());
        assert_eq!(
            lost.len(),
            2,
            "a dropped session loses everything: {lost:?}"
        );
    }

    /// Reactors with the same name in different tenants have separate owners.
    /// If they had one owner, the loss of one looks like the loss of both. Or,
    /// worse, the lock of one hides the loss of the other.
    #[test]
    fn tenants_are_independent_ownership_units() {
        let mut state = OwnershipState::new();
        let t1 = id(Some("t1"), "orders");
        let t2 = id(Some("t2"), "orders");
        state.record_claimed(t1.clone());
        state.record_claimed(t2.clone());
        assert_eq!(state.len(), 2, "same name in two tenants must be two units");

        let held: HashSet<i64> = [t1.lock_key()].into_iter().collect();
        assert_eq!(state.diff_against_held_keys(&held), vec![t2]);
    }

    #[test]
    fn lost_ordering_is_deterministic() {
        let mut state = OwnershipState::new();
        for (t, n) in [
            (Some("t2"), "b"),
            (Some("t1"), "b"),
            (Some("t1"), "a"),
            (None, "z"),
        ] {
            state.record_claimed(id(t, n));
        }
        let lost = state.diff_against_held_keys(&HashSet::new());
        let seen: Vec<(Option<String>, String)> = lost
            .iter()
            .map(|r| (r.tenant.clone(), r.name.clone()))
            .collect();
        let mut expected = seen.clone();
        expected.sort();
        assert_eq!(seen, expected, "lost list must be sorted for stable logs");
    }

    #[test]
    fn watchdog_continues_while_ownership_is_confirmed() {
        let mut w = OwnershipWatchdog::new(3);
        assert_eq!(
            w.observe(OwnershipCheck::AllHeld, &[]),
            WatchdogAction::Continue
        );
        assert_eq!(w.consecutive_indeterminate(), 0);
    }

    #[test]
    fn watchdog_stops_exactly_the_reactors_reported_lost() {
        let mut w = OwnershipWatchdog::new(3);
        let a = id(Some("t1"), "r1");
        let owned = vec![a.clone(), id(Some("t1"), "r2")];
        assert_eq!(
            w.observe(OwnershipCheck::Lost(vec![a.clone()]), &owned),
            WatchdogAction::StopReactors(vec![a]),
            "a definitive loss must stop ONLY the lost reactors, not everything"
        );
    }

    /// Short failures must not stop healthy reactors. Else reactors stop and
    /// start on each usual short error.
    #[test]
    fn watchdog_tolerates_indeterminate_below_the_threshold() {
        let mut w = OwnershipWatchdog::new(3);
        let owned = vec![id(Some("t1"), "r1")];
        for i in 1..3 {
            assert_eq!(
                w.observe(OwnershipCheck::Indeterminate("blip".into()), &owned),
                WatchdogAction::Continue,
                "indeterminate #{i} is below the threshold and must be tolerated"
            );
        }
    }

    /// The safety rule: checks that fail for a long time mean a PRESUMED LOSS.
    /// If we cannot reach Postgres, our session probably ended. Postgres
    /// released our locks when it dropped, so another replica can own these
    /// reactors now. A new claim recovers a stop. A replica that continues to run
    /// causes a split brain that processes each event twice, and nobody sees
    /// it.
    #[test]
    fn watchdog_presumes_loss_after_sustained_indeterminacy() {
        let mut w = OwnershipWatchdog::new(3);
        let owned = vec![id(Some("t1"), "r1"), id(None, "r2")];
        w.observe(OwnershipCheck::Indeterminate("1".into()), &owned);
        w.observe(OwnershipCheck::Indeterminate("2".into()), &owned);
        assert_eq!(
            w.observe(OwnershipCheck::Indeterminate("3".into()), &owned),
            WatchdogAction::StopAllPresumedLost(owned.clone()),
            "crossing the threshold must stop everything we believed we owned"
        );
    }

    /// A good check sets the count back to zero. So failures between healthy
    /// checks never add up to a stop with no cause.
    #[test]
    fn watchdog_streak_resets_on_a_successful_check() {
        let mut w = OwnershipWatchdog::new(3);
        let owned = vec![id(Some("t1"), "r1")];
        w.observe(OwnershipCheck::Indeterminate("1".into()), &owned);
        w.observe(OwnershipCheck::Indeterminate("2".into()), &owned);
        assert_eq!(w.consecutive_indeterminate(), 2);

        w.observe(OwnershipCheck::AllHeld, &owned);
        assert_eq!(
            w.consecutive_indeterminate(),
            0,
            "success must clear the streak"
        );

        // Two more must still be tolerated — proving the reset was real.
        assert_eq!(
            w.observe(OwnershipCheck::Indeterminate("3".into()), &owned),
            WatchdogAction::Continue
        );
        assert_eq!(
            w.observe(OwnershipCheck::Indeterminate("4".into()), &owned),
            WatchdogAction::Continue
        );
    }

    /// A clear `Lost` also sets the count back to zero. We got an answer, so
    /// the unknown checks before it say nothing about the next check.
    #[test]
    fn watchdog_streak_resets_on_a_definitive_loss() {
        let mut w = OwnershipWatchdog::new(2);
        let a = id(Some("t1"), "r1");
        w.observe(
            OwnershipCheck::Indeterminate("1".into()),
            std::slice::from_ref(&a),
        );
        w.observe(
            OwnershipCheck::Lost(vec![a.clone()]),
            std::slice::from_ref(&a),
        );
        assert_eq!(w.consecutive_indeterminate(), 0);
    }

    /// A limit of zero stops reactors on the first short error.
    #[test]
    fn watchdog_threshold_is_clamped_to_at_least_one() {
        let mut w = OwnershipWatchdog::new(0);
        let owned = vec![id(Some("t1"), "r1")];
        assert_eq!(
            w.observe(OwnershipCheck::Indeterminate("x".into()), &owned),
            WatchdogAction::StopAllPresumedLost(owned),
            "clamped to 1: still stops, but on a defined threshold rather than \
             a divide-by-zero-ish 0"
        );
    }

    /// The condition on the session is the difference between "we still hold
    /// it" and "some session holds it". Without it, each liveness check
    /// passes while another replica owns the reactor.
    #[test]
    fn held_locks_sql_is_scoped_to_this_session() {
        assert!(
            SESSION_HELD_LOCKS_SQL.contains("pid = pg_backend_pid()"),
            "liveness check MUST be scoped to this session, else another \
             replica's lock reads as our own"
        );
        assert!(SESSION_HELD_LOCKS_SQL.contains("granted"));
        assert!(SESSION_HELD_LOCKS_SQL.contains("objsubid = 1"));
    }
}
