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

//! Unified login-throttle DAL: the brute-force defense for local login
//! (CLOACINA-T-0923, closes COLLIERY-I-0117 OQ-13 "required before production").
//!
//! Argon2id makes each guess expensive for the **server**, not for the
//! attacker. Without this DAL, nothing limits a long series of guesses
//! against a known username, and `/v1/auth/local/login` is open to credential
//! stuffing.
//!
//! **Persisted, not per-replica.** An attacker can spread attempts across
//! replicas behind a load balancer, so a counter in the memory of one replica
//! does not stop them. Also, replica B cannot see a lockout that replica A
//! decides. The CLOACINA-T-0916 `ws_tickets` move has the same lesson and the same DAL
//! shape.
//!
//! # Why dual-keyed
//!
//! Each failed attempt increments **two** independent counters when the IP
//! policy is on. The login route refuses a login if **either** counter has a
//! lock:
//!
//! | key | catches | threshold |
//! |-----|---------|-----------|
//! | `u:<tenant-or-_>/<username>` | an attacker rotating source IPs against one account | low (default 5) |
//! | `ip:<source>` | one host spraying many usernames, none of which alone trips | high (default 50) |
//!
//! One scope alone is not sufficient. With a username key only, a single host
//! can try a full list of users. A botnet or an open proxy pool defeats an IP
//! key only. A composite `(username, ip)` key is the worst option: it resets on
//! each new source IP, so it stops neither attack. The IP threshold is an order
//! of magnitude higher than the username threshold. Thus a shared-NAT office
//! does not lock itself out after some typos.
//!
//! # Not an enumeration oracle
//!
//! The caller records a failure for an **unknown** username in the same way as
//! for a real one. Thus the `429` of a locked key says only "this key has
//! failures". It never says "this account exists". See `routes/local_auth.rs`.
//!
//! # Decay and reset
//!
//! A counter whose last failure is older than [`ThrottlePolicy::decay`] starts
//! again. A successful login clears the *username* key fully, so a legitimate
//! user does not keep old failures. A successful login does **not** clear the
//! IP key. If it did, an attacker with one valid account could reset the spray
//! counter at any time. The IP key decays instead.

use super::DAL;
use super::models::{NewUnifiedLoginThrottle, UnifiedLoginThrottle};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use cloacina::database::WriteTransaction;
use cloacina::database::schema::unified::login_throttle;
use cloacina::database::universal_types::UniversalTimestamp;
use cloacina::error::ValidationError;
use diesel::prelude::*;

/// Scope label of username rows. The metric and audit labels use it too.
pub const SCOPE_USERNAME: &str = "username";
/// Scope label for source-IP rows.
pub const SCOPE_IP: &str = "ip";

/// Build the username-scoped throttle key. `tenant` is the tenant selector of
/// the login request. `None` (a global account) becomes `_`, so the two
/// namespaces never collide.
pub fn username_key(tenant: Option<&str>, username: &str) -> String {
    format!("u:{}/{}", tenant.unwrap_or("_"), username)
}

/// Build the source-IP-scoped throttle key.
pub fn ip_key(ip: &str) -> String {
    format!("ip:{ip}")
}

/// Tunables for one throttle scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottlePolicy {
    /// Consecutive failures tolerated before the key locks.
    pub threshold: i32,
    /// Lock duration for the first failure past the threshold. Each further
    /// failure doubles it, up to `max_lock`.
    pub base_lock: ChronoDuration,
    /// Ceiling on the exponential backoff.
    pub max_lock: ChronoDuration,
    /// Idle period after which a counter is stale and starts again.
    pub decay: ChronoDuration,
}

impl ThrottlePolicy {
    /// Default username-scoped policy: 5 failures, then a 30s lock that
    /// doubles up to 15min. A counter resets after 15 idle minutes.
    pub fn username_default() -> Self {
        Self {
            threshold: 5,
            base_lock: ChronoDuration::seconds(30),
            max_lock: ChronoDuration::minutes(15),
            decay: ChronoDuration::minutes(15),
        }
    }

    /// Default source-IP policy: 50 failures, then a 15min lock. Its threshold
    /// is an order of magnitude higher than the username threshold, so shared
    /// NAT does not cause a lockout. It still limits a single host that sprays
    /// a user list.
    pub fn ip_default() -> Self {
        Self {
            threshold: 50,
            base_lock: ChronoDuration::minutes(15),
            max_lock: ChronoDuration::minutes(15),
            decay: ChronoDuration::minutes(15),
        }
    }

    /// Lock window for the `n`-th consecutive failure (1-based). Failures at or
    /// below `threshold` do not lock.
    fn lock_for(&self, failure_count: i32) -> Option<ChronoDuration> {
        let over = failure_count - self.threshold;
        if over <= 0 {
            return None;
        }
        // 2^(over-1), saturating well before ChronoDuration overflows.
        let shift = (over - 1).clamp(0, 20) as u32;
        let scaled = self
            .base_lock
            .checked_mul(1i32 << shift)
            .unwrap_or(self.max_lock);
        Some(if scaled > self.max_lock {
            self.max_lock
        } else {
            scaled
        })
    }
}

/// The post-write state of a throttle key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThrottleState {
    pub scope: String,
    /// Consecutive failures after this write.
    pub failure_count: i32,
    /// The time after which the key accepts attempts again. `None` when the
    /// key has no lock.
    pub locked_until: Option<DateTime<Utc>>,
    /// True when *this* write pushed the key into a lock. The caller audits
    /// and counts this edge only, so it logs a lockout once, not once per
    /// later attempt.
    pub newly_locked: bool,
}

/// Data access layer for failed-login counters.
#[derive(Clone)]
pub struct LoginThrottleDAL<'a> {
    dal: &'a DAL,
}

impl<'a> LoginThrottleDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Returns the lock expiry of `key` when `key` has a lock now.
    ///
    /// Read-only and cheap. This is the gate before the password check, so it
    /// must not become the expensive part of a login attempt.
    pub async fn locked_until(&self, key: &str) -> Result<Option<DateTime<Utc>>, ValidationError> {
        let key = key.to_string();
        let now = UniversalTimestamp::now();
        let row: Option<UnifiedLoginThrottle> = cloacina::interact_on_backend!(self.dal, |conn| {
            login_throttle::table
                .filter(login_throttle::throttle_key.eq(&key))
                .first::<UnifiedLoginThrottle>(conn)
                .optional()
        })
        .map_err(ValidationError::from)?;
        Ok(row
            .and_then(|r| r.locked_until)
            .filter(|t| t.0 > now.0)
            .map(|t| t.0))
    }

    /// Record one failed attempt against `key` and return the resulting state.
    ///
    /// The read and the write occur in one transaction. Thus two concurrent
    /// attempts (on any replica) cannot both read the same count and write the
    /// same increment. A counter idle longer than `policy.decay` restarts at 1.
    pub async fn record_failure(
        &self,
        key: &str,
        scope: &str,
        policy: ThrottlePolicy,
    ) -> Result<ThrottleState, ValidationError> {
        let key = key.to_string();
        let scope = scope.to_string();
        let now = UniversalTimestamp::now();

        let state: ThrottleState = cloacina::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<ThrottleState, diesel::result::Error, _>(|conn| {
                let existing: Option<UnifiedLoginThrottle> = login_throttle::table
                    .filter(login_throttle::throttle_key.eq(&key))
                    .first::<UnifiedLoginThrottle>(conn)
                    .optional()?;

                // Was the key already locked before this write? Used to report
                // the lock *edge* exactly once.
                let was_locked = existing
                    .as_ref()
                    .and_then(|r| r.locked_until)
                    .map(|t| t.0 > now.0)
                    .unwrap_or(false);

                let (failure_count, first_failure_at) = match &existing {
                    // Stale counter — the attacker (or the forgetful human)
                    // went quiet long enough; start over.
                    Some(r) if now.0 - r.last_failure_at.0 > policy.decay => (1, now),
                    Some(r) => (r.failure_count.saturating_add(1), r.first_failure_at),
                    None => (1, now),
                };

                let locked_until = policy
                    .lock_for(failure_count)
                    .map(|d| UniversalTimestamp(now.0 + d));

                let row = NewUnifiedLoginThrottle {
                    throttle_key: key.clone(),
                    scope: scope.clone(),
                    failure_count,
                    first_failure_at,
                    last_failure_at: now,
                    locked_until,
                };

                if existing.is_some() {
                    diesel::update(
                        login_throttle::table.filter(login_throttle::throttle_key.eq(&key)),
                    )
                    .set(&row)
                    .execute(conn)?;
                } else {
                    diesel::insert_into(login_throttle::table)
                        .values(&row)
                        .execute(conn)?;
                }

                Ok(ThrottleState {
                    scope: scope.clone(),
                    failure_count,
                    locked_until: locked_until.map(|t| t.0),
                    newly_locked: locked_until.is_some() && !was_locked,
                })
            })
        })
        .map_err(ValidationError::from)?;

        Ok(state)
    }

    /// Forget `key` fully. The login route calls this after a successful
    /// login, so the counter of a legitimate user does not carry over. Returns
    /// true if it removed a row.
    pub async fn clear(&self, key: &str) -> Result<bool, ValidationError> {
        let key = key.to_string();
        let n: usize = cloacina::interact_on_backend!(self.dal, |conn| {
            diesel::delete(login_throttle::table.filter(login_throttle::throttle_key.eq(&key)))
                .execute(conn)
        })
        .map_err(ValidationError::from)?;
        Ok(n > 0)
    }

    /// Drop counters idle for longer than `older_than` **and** without a lock
    /// now. This keeps the table small without a dedicated sweeper. The login
    /// route calls it after each successful login.
    pub async fn prune_idle(&self, older_than: ChronoDuration) -> Result<usize, ValidationError> {
        let now = UniversalTimestamp::now();
        let cutoff = UniversalTimestamp(now.0 - older_than);
        cloacina::interact_on_backend!(self.dal, |conn| {
            diesel::delete(
                login_throttle::table
                    .filter(login_throttle::last_failure_at.lt(cutoff))
                    .filter(
                        login_throttle::locked_until
                            .is_null()
                            .or(login_throttle::locked_until.lt(now)),
                    ),
            )
            .execute(conn)
        })
        .map_err(ValidationError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ServiceDal;
    use cloacina::database::{Database, test_database, test_database_file};

    #[test]
    fn keys_are_scoped_and_do_not_collide() {
        assert_eq!(username_key(Some("acme"), "bob"), "u:acme/bob");
        assert_eq!(username_key(None, "bob"), "u:_/bob");
        assert_ne!(username_key(Some("acme"), "bob"), ip_key("acme/bob"));
    }

    #[test]
    fn backoff_is_exponential_and_capped() {
        let p = ThrottlePolicy::username_default();
        assert_eq!(p.lock_for(1), None, "under threshold must not lock");
        assert_eq!(p.lock_for(5), None, "at threshold must not lock");
        assert_eq!(p.lock_for(6), Some(ChronoDuration::seconds(30)));
        assert_eq!(p.lock_for(7), Some(ChronoDuration::seconds(60)));
        assert_eq!(p.lock_for(8), Some(ChronoDuration::seconds(120)));
        // Capped, and never overflows however far the attacker pushes.
        assert_eq!(p.lock_for(100), Some(ChronoDuration::minutes(15)));
        assert_eq!(p.lock_for(i32::MAX), Some(ChronoDuration::minutes(15)));
    }

    #[test]
    fn ip_policy_is_far_looser_than_username_policy() {
        // A shared-NAT office must not lock out because five people fat-finger
        // their passwords.
        assert!(
            ThrottlePolicy::ip_default().threshold
                > ThrottlePolicy::username_default().threshold * 5
        );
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
    fn fast_policy() -> ThrottlePolicy {
        ThrottlePolicy {
            threshold: 3,
            base_lock: ChronoDuration::milliseconds(150),
            max_lock: ChronoDuration::milliseconds(150),
            decay: ChronoDuration::minutes(15),
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn locks_after_threshold_then_expires() {
        let dal = DAL::new(test_database().await);
        let t = dal.login_throttle();
        let key = username_key(Some("acme"), "bob");
        let p = fast_policy();

        for _ in 0..3 {
            let s = t.record_failure(&key, SCOPE_USERNAME, p).await.unwrap();
            assert!(s.locked_until.is_none(), "must not lock at/below threshold");
        }
        assert!(t.locked_until(&key).await.unwrap().is_none());

        let s = t.record_failure(&key, SCOPE_USERNAME, p).await.unwrap();
        assert_eq!(s.failure_count, 4);
        assert!(s.newly_locked, "the crossing attempt reports the edge");
        assert!(t.locked_until(&key).await.unwrap().is_some());

        // A further failure while locked is not a *new* lockout (so the audit
        // event / metric fires once per lock, not once per attempt).
        let s = t.record_failure(&key, SCOPE_USERNAME, p).await.unwrap();
        assert!(!s.newly_locked);

        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(
            t.locked_until(&key).await.unwrap().is_none(),
            "lock must expire on its own"
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn success_clears_the_counter() {
        let dal = DAL::new(test_database().await);
        let t = dal.login_throttle();
        let key = username_key(None, "carol");
        let p = fast_policy();

        t.record_failure(&key, SCOPE_USERNAME, p).await.unwrap();
        t.record_failure(&key, SCOPE_USERNAME, p).await.unwrap();
        assert!(t.clear(&key).await.unwrap(), "row existed");

        // Next failure starts from scratch, so the user is not one strike from
        // a lockout after finally logging in.
        let s = t.record_failure(&key, SCOPE_USERNAME, p).await.unwrap();
        assert_eq!(s.failure_count, 1);
    }

    /// The multi-replica contract, as in the CLOACINA-T-0916 ws-ticket test. A
    /// DIFFERENT DAL handle over the same database sees the failures that one
    /// handle records, and it enforces the lock.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn throttle_state_is_shared_across_handles() {
        let (_dir, url) = test_database_file();
        let dal_a = dal_for(&url).await;
        let dal_b = DAL::new(Database::new(&url, "", 5));
        let key = username_key(Some("acme"), "dave");
        let p = ThrottlePolicy {
            threshold: 3,
            base_lock: ChronoDuration::seconds(60),
            max_lock: ChronoDuration::seconds(60),
            decay: ChronoDuration::minutes(15),
        };

        // Replica A takes two strikes, replica B takes the next two.
        dal_a
            .login_throttle()
            .record_failure(&key, SCOPE_USERNAME, p)
            .await
            .unwrap();
        dal_a
            .login_throttle()
            .record_failure(&key, SCOPE_USERNAME, p)
            .await
            .unwrap();
        let s = dal_b
            .login_throttle()
            .record_failure(&key, SCOPE_USERNAME, p)
            .await
            .unwrap();
        assert_eq!(s.failure_count, 3, "B must continue A's count, not restart");
        let s = dal_b
            .login_throttle()
            .record_failure(&key, SCOPE_USERNAME, p)
            .await
            .unwrap();
        assert!(s.newly_locked);

        // ...and the lock decided on B is enforced on A.
        assert!(
            dal_a
                .login_throttle()
                .locked_until(&key)
                .await
                .unwrap()
                .is_some()
        );

        // Clearing on A releases B too.
        dal_a.login_throttle().clear(&key).await.unwrap();
        assert!(
            dal_b
                .login_throttle()
                .locked_until(&key)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn stale_counters_decay_and_prune() {
        let dal = DAL::new(test_database().await);
        let t = dal.login_throttle();
        let key = username_key(None, "erin");
        let p = ThrottlePolicy {
            threshold: 3,
            base_lock: ChronoDuration::milliseconds(50),
            max_lock: ChronoDuration::milliseconds(50),
            decay: ChronoDuration::milliseconds(100),
        };

        t.record_failure(&key, SCOPE_USERNAME, p).await.unwrap();
        t.record_failure(&key, SCOPE_USERNAME, p).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let s = t.record_failure(&key, SCOPE_USERNAME, p).await.unwrap();
        assert_eq!(s.failure_count, 1, "idle counter restarts");

        // Idle + unlocked rows are pruned; a live lock is not.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(
            t.prune_idle(ChronoDuration::milliseconds(100))
                .await
                .unwrap(),
            1
        );
    }

    /// CLOACINA-T-1705: a failed login counts on SQLite while another
    /// connection writes. Before, the call read the count first and then failed
    /// at once with "database is locked". The login route logs such an error and
    /// goes on, so the failure did not count for the lockout.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn failures_while_another_connection_writes_all_count() {
        use diesel::Connection;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("throttle.db");
        let dal = dal_for(&format!("sqlite://{}", file.display())).await;
        let key = username_key(Some("acme"), "robin");
        let t = dal.login_throttle();

        let mut other = diesel::SqliteConnection::establish(file.to_str().unwrap()).unwrap();
        diesel::sql_query("BEGIN IMMEDIATE")
            .execute(&mut other)
            .unwrap();
        let free = async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            diesel::sql_query("COMMIT").execute(&mut other).unwrap();
        };
        let policy = ThrottlePolicy {
            base_lock: ChronoDuration::minutes(1),
            max_lock: ChronoDuration::minutes(1),
            ..fast_policy()
        };
        let (a, b, c, d, ()) = tokio::join!(
            t.record_failure(&key, SCOPE_USERNAME, policy),
            t.record_failure(&key, SCOPE_USERNAME, policy),
            t.record_failure(&key, SCOPE_USERNAME, policy),
            t.record_failure(&key, SCOPE_USERNAME, policy),
            free
        );
        let mut counts: Vec<i32> = [a, b, c, d]
            .into_iter()
            .map(|state| state.expect("the failure counts").failure_count)
            .collect();
        counts.sort_unstable();
        assert_eq!(counts, [1, 2, 3, 4]);
        assert!(
            t.locked_until(&key).await.unwrap().is_some(),
            "the failure over the threshold starts the lockout"
        );
    }
}
