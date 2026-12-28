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

//! Leader election for the fleet control loop (CLOACINA-T-0811).
//!
//! The autoscale and reconcile control loop must run on exactly ONE replica at
//! a time (NFR-003). If two replicas scale the same tenant at the same time,
//! they apply each change twice and go past the target. A **Postgres
//! session-level advisory lock** on a fixed key gives one writer.
//!
//! On each tick, the leader election helper runs `pg_try_advisory_lock($K)`:
//! - It gets the lock → this replica is the leader for the tick. It runs
//!   `work`, then `pg_advisory_unlock($K)`.
//! - It does not get the lock → another replica holds the lock. This replica
//!   skips the tick.
//!
//! ## Failover
//! A session-level advisory lock belongs to the Postgres *session*
//! (connection) that took it. If the leader replica crashes, its TCP
//! connection drops. Postgres ends the session and **releases** the lock
//! itself. Then `pg_try_advisory_lock` of the next replica succeeds. No lease
//! or heartbeat records are necessary.
//!
//! ## Why the tick holds one pooled connection
//! Advisory locks belong to a *session*. `pg_advisory_unlock` succeeds only on
//! the session that took the lock.
//!
//! The database access goes through a
//! `deadpool` connection pool. To lock and unlock on one session, the tick
//! holds one pooled connection (`Object`) for its full time. It locks on the
//! connection, runs `work`, unlocks on it, then gives it back to the pool.
//! This is brief (one control tick). It is NOT a leader connection for the
//! life of the server. The database calls of `work` take *other* connections
//! from the pool, so the lock does not affect them.
//!
//! ## When the unlock does not succeed
//! A connection that goes back to the pool with the lock keeps the lock, and
//! no replica gets it again (CLOACINA-T-1701). Thus the tick closes the
//! connection when the unlock fails, when it gets no answer, or when `work`
//! panics or stops. Postgres then releases the lock.

use cloacina::database::Database;
use std::future::Future;
use std::time::Duration;
use tracing::warn;

/// The longest time to get the connection and the lock, and the longest time
/// of the unlock (CLOACINA-T-1701). The two waits of the pool, 30 s each, fit
/// in it.
#[cfg(feature = "postgres")]
const LOCK_CALL_LIMIT: Duration = Duration::from_secs(90);

/// The fixed advisory lock key for "cloacina fleet control" (CLOACINA-T-0811 /
/// COLLIERY-I-0126). Each value works if all replicas agree. This value holds
/// the task and initiative numbers (`0811`, `0127`). Thus grep finds it, and
/// it is unlikely to collide with the advisory lock of another subsystem.
pub const FLEET_CONTROL_LOCK_KEY: i64 = 8_110_127;

#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
struct AdvisoryLockRow {
    #[diesel(sql_type = diesel::sql_types::Bool)]
    locked: bool,
}

/// Runs `work` only if this replica wins fleet leadership for the call. It
/// ALWAYS releases the lock after that.
///
/// Returns `Some(work's output)` when this replica took the leadership and
/// `work` ran. Returns `None` when another replica holds the lock, or when the
/// lock query failed. This is fail-safe: a replica that cannot talk to
/// Postgres must not think that it is the leader.
///
/// Only the leader path builds and runs `work`. Thus callers can put the
/// control loop body, which can be expensive, behind it. Follower replicas do
/// not pay for it.
#[cfg(feature = "postgres")]
pub async fn with_fleet_leadership<F, Fut, T>(db: &Database, work: F) -> Option<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    with_advisory_leadership(db, FLEET_CONTROL_LOCK_KEY, "fleet", work).await
}

/// Runs `work` while it holds the fleet lock, and waits for the lock up to
/// `max_wait` (CLOACINA-T-1095). Tenant removal uses it. While it removes the
/// agents of a tenant and their rows, no fleet tick can start them again.
///
/// Returns `None` when it does not get the lock in `max_wait`. Then another
/// replica held the lock for all that time, or Postgres was not reachable.
/// `work` did not run then.
#[cfg(feature = "postgres")]
pub async fn with_fleet_lock_waiting<F, Fut, T>(
    db: &Database,
    max_wait: Duration,
    work: F,
) -> Option<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    const RETRY: Duration = Duration::from_millis(250);
    let deadline = tokio::time::Instant::now() + max_wait;
    let mut work = Some(work);
    loop {
        let out = with_advisory_leadership(db, FLEET_CONTROL_LOCK_KEY, "tenant removal", || {
            let work = work.take().expect("work runs at most once");
            work()
        })
        .await;
        if out.is_some() || work.is_none() {
            return out;
        }
        if tokio::time::Instant::now() + RETRY > deadline {
            return None;
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// The same single-replica gate for each advisory lock `key`
/// (CLOACINA-T-1023). It runs `work` only if this replica takes
/// `pg_try_advisory_lock(key)`. It ALWAYS releases the lock after that.
/// `what` names the loop in log lines.
///
/// Each background loop that must run on one replica at a time uses its own
/// key, so the loops do not block each other. The return value and the
/// fail-safe behavior are those of [`with_fleet_leadership`].
#[cfg(feature = "postgres")]
pub async fn with_advisory_leadership<F, Fut, T>(
    db: &Database,
    key: i64,
    what: &'static str,
    work: F,
) -> Option<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    let session =
        match tokio::time::timeout(LOCK_CALL_LIMIT, LockSession::take(db, key, what)).await {
            // Another replica leads this tick, or a warning is in the log.
            Ok(None) => return None,
            Ok(Some(session)) => session,
            Err(_) => {
                warn!(
                    what,
                    limit_s = LOCK_CALL_LIMIT.as_secs(),
                    "leadership: no answer from the database for the lock; skipping tick"
                );
                return None;
            }
        };

    // We are the leader. Run the work, then ALWAYS unlock.
    let out = work().await;
    session.unlock().await;
    Some(out)
}

/// The one pooled connection that holds the advisory lock `key`. A drop
/// closes the connection, and Postgres releases the lock. Only
/// [`Self::unlock`] gives the connection back to the pool.
#[cfg(feature = "postgres")]
struct LockSession {
    conn: Option<PgObject>,
    key: i64,
    what: &'static str,
}

#[cfg(feature = "postgres")]
type PgObject = deadpool::managed::Object<deadpool_diesel::postgres::Manager>;

#[cfg(feature = "postgres")]
impl LockSession {
    /// Takes a connection and tries the lock. It does not wait for the lock.
    /// `None` when another session holds the lock, or a call fails. A failure
    /// goes to the log.
    async fn take(db: &Database, key: i64, what: &'static str) -> Option<Self> {
        let conn = match db.get_postgres_connection().await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, what, "leadership: failed to acquire a connection; skipping tick");
                return None;
            }
        };
        // From here a drop closes the connection: a call that ends at the
        // limit can still take the lock.
        let session = Self {
            conn: Some(conn),
            key,
            what,
        };
        match session.call("pg_try_advisory_lock").await {
            Ok(true) => Some(session),
            Ok(false) => {
                session.give_back();
                None
            }
            Err(e) => {
                warn!(error = %e, what, "leadership: pg_try_advisory_lock query failed; skipping tick");
                None
            }
        }
    }

    /// Runs the lock function `function` on the session, and gives its answer.
    async fn call(&self, function: &str) -> Result<bool, String> {
        let sql = format!("SELECT {function}({}) AS locked", self.key);
        let conn = self.conn.as_ref().ok_or("the connection is gone")?;
        conn.interact(move |conn| {
            use diesel::RunQueryDsl;
            diesel::sql_query(sql).get_result::<AdvisoryLockRow>(conn)
        })
        .await
        .map_err(|e| e.to_string())?
        .map(|row| row.locked)
        .map_err(|e| e.to_string())
    }

    /// Releases the lock. When that does not succeed, the drop closes the
    /// connection.
    async fn unlock(self) {
        let unlock = self.call("pg_advisory_unlock");
        let error = match tokio::time::timeout(LOCK_CALL_LIMIT, unlock).await {
            Ok(Ok(true)) => return self.give_back(),
            Ok(Ok(false)) => "the session did not hold the lock".to_string(),
            Ok(Err(e)) => e,
            Err(_) => format!("no answer in {} s", LOCK_CALL_LIMIT.as_secs()),
        };
        warn!(
            error,
            what = self.what,
            "leadership: the unlock failed; the connection is closed, so that Postgres releases \
             the lock"
        );
    }

    /// Gives the connection back to the pool. The session must not hold the
    /// lock.
    fn give_back(mut self) {
        drop(self.conn.take());
    }
}

#[cfg(feature = "postgres")]
impl Drop for LockSession {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            // Out of the pool: the drop of the connection closes it.
            drop(PgObject::take(conn));
        }
    }
}

/// The database session that holds the fleet lock, as text for a log line: its
/// process id, its address and its start. `None` when no session holds it, or
/// the read fails.
#[cfg(feature = "postgres")]
pub async fn fleet_lock_holder(db: &Database) -> Option<String> {
    #[derive(diesel::QueryableByName)]
    struct Holder {
        #[diesel(sql_type = diesel::sql_types::Text)]
        holder: String,
    }
    // The key fits in the low half of the 64 bits: `classid` is 0.
    let sql = format!(
        "SELECT concat('pid ', a.pid, ' from ', coalesce(host(a.client_addr), 'local'), \
         ', connected since ', a.backend_start) AS holder \
         FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE l.locktype = 'advisory' AND l.granted AND l.classid = 0 \
         AND l.objid = {FLEET_CONTROL_LOCK_KEY} AND l.objsubid = 1 \
         AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())"
    );
    let read = async {
        let conn = db.get_postgres_connection().await.ok()?;
        conn.interact(move |conn| {
            use diesel::RunQueryDsl;
            diesel::sql_query(sql).get_result::<Holder>(conn)
        })
        .await
        .ok()?
        .ok()
        .map(|row| row.holder)
    };
    tokio::time::timeout(LOCK_CALL_LIMIT, read).await.ok()?
}
