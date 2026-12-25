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

use cloacina::database::Database;
use std::future::Future;
use tracing::warn;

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
    max_wait: std::time::Duration,
    work: F,
) -> Option<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    const RETRY: std::time::Duration = std::time::Duration::from_millis(250);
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
// Cognitive complexity 50 (limit 25), 8 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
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
    // Hold ONE pooled connection for the whole tick so lock + unlock land on the
    // same Postgres session (see module docs).
    let conn = match db.get_postgres_connection().await {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, what, "leadership: failed to acquire a connection; skipping tick");
            return None;
        }
    };

    // Try to take the lock. A non-blocking try: if another replica holds it we
    // get `false` and bow out rather than queueing.
    let lock_sql = format!("SELECT pg_try_advisory_lock({key}) AS locked");
    let acquired = match conn
        .interact(move |conn| {
            use diesel::RunQueryDsl;
            diesel::sql_query(lock_sql).get_result::<AdvisoryLockRow>(conn)
        })
        .await
    {
        Ok(Ok(row)) => row.locked,
        Ok(Err(e)) => {
            warn!(error = %e, what, "leadership: pg_try_advisory_lock query failed; skipping tick");
            return None;
        }
        Err(e) => {
            warn!(error = %e, what, "leadership: interact failed during lock; skipping tick");
            return None;
        }
    };

    if !acquired {
        // Another replica leads this tick. Drop the connection back to the pool.
        return None;
    }

    // We are the leader. Run the work, then ALWAYS unlock.
    let out = work().await;

    let unlock_sql = format!("SELECT pg_advisory_unlock({key}) AS locked");
    match conn
        .interact(move |conn| {
            use diesel::RunQueryDsl;
            diesel::sql_query(unlock_sql).get_result::<AdvisoryLockRow>(conn)
        })
        .await
    {
        Ok(Ok(row)) if row.locked => {}
        Ok(Ok(_)) => warn!(
            what,
            "leadership: pg_advisory_unlock returned false (lock was not held on this \
             session); the lock will free when this connection is recycled"
        ),
        Ok(Err(e)) => warn!(error = %e, what, "leadership: pg_advisory_unlock query failed"),
        Err(e) => warn!(error = %e, what, "leadership: interact failed during unlock"),
    }

    Some(out)
}
