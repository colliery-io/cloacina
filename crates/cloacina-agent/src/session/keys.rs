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

//! The keys of the agent.
//!
//! - The one-time keys of the secrets (CLOACINA-T-0861, CLOACINA-T-1172). The
//!   agent sends the public halves at registration and when a heartbeat
//!   answer asks for more. The server uses one key for each dispatch with
//!   secrets. The private halves stay in the pool of the agent process.
//! - The expiry of the API key of the agent (CLOACINA-T-1083).

use cloacina::security::AgentKeyPool;
use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AgentKeyReplenishRequest, AgentKeyReplenishResponse, EphemeralKeyEntry,
};
use tokio::sync::Mutex as AsyncMutex;
use tracing::{debug, info, warn};

use super::{ApiKey, Session};

/// CLOACINA-T-0861 / D-5: how many one-time ephemeral keys the agent advertises
/// at registration, and the most keys it makes for one heartbeat answer. The
/// server uses one key for each dispatch with secrets. So this is the count
/// of such dispatches that the server can send before the pool needs more keys.
pub(crate) const KEY_POOL_TARGET: usize = 32;
/// CLOACINA-T-1172: the most private keys that the agent keeps. Past it, the
/// agent drops the oldest keys. The server never asks for a key that it no
/// longer holds. An example is the key of a roster row that the server
/// removed and registered again. Four times the target keeps each key that the server can
/// still hold (at most twice the target).
pub(crate) const KEY_POOL_MAX_HELD: usize = 4 * KEY_POOL_TARGET;

/// CLOACINA-T-1172: how many keys the agent makes for a heartbeat answer that
/// asks for `requested`. That is what the server's shared pool lacks, at most
/// the target. The agent does not top up by its own count: its count says
/// nothing of the pool that the server holds.
fn keys_to_mint(requested: usize) -> usize {
    requested.min(KEY_POOL_TARGET)
}

/// Days before its key expires that an agent warns (CLOACINA-T-1083). The
/// Kubernetes actuator replaces its agents' keys at the same point by default.
const KEY_EXPIRY_WARNING_DAYS: i64 = 10;

/// What the agent logs about its key's expiry (CLOACINA-T-1083).
#[derive(Debug, PartialEq, Eq)]
enum KeyExpiryLog {
    /// The key does not expire, or the server did not say.
    None,
    /// The key expires at this time, after the end of the warning window.
    ExpiresAt(chrono::DateTime<chrono::Utc>),
    /// The key expires within the warning window.
    ExpiresSoon(chrono::DateTime<chrono::Utc>),
    /// The value from the server is not an RFC 3339 time.
    Unreadable(String),
}

fn key_expiry_log(raw: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> KeyExpiryLog {
    let Some(raw) = raw else {
        return KeyExpiryLog::None;
    };
    match chrono::DateTime::parse_from_rfc3339(raw) {
        Ok(at) => {
            let at = at.with_timezone(&chrono::Utc);
            if at - now < chrono::Duration::days(KEY_EXPIRY_WARNING_DAYS) {
                KeyExpiryLog::ExpiresSoon(at)
            } else {
                KeyExpiryLog::ExpiresAt(at)
            }
        }
        Err(_) => KeyExpiryLog::Unreadable(raw.to_string()),
    }
}

fn warn_key_expires_soon(at: chrono::DateTime<chrono::Utc>) {
    warn!(
        key_expires_at = %at.to_rfc3339(),
        "the agent's API key expires soon; after it the server refuses the agent \
         (401 key_expired). The server renews a key of the Kubernetes actuator by itself. \
         Give the agent a new key before then if a person made this one"
    );
}

/// How long after the start of the warning window the warning waits. By then
/// the agent has renewed a key that the server renews (CLOACINA-T-1488).
const RENEWAL_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// Logs the key's expiry at register. When the expiry is after the warning
/// window, a task warns when the window starts, unless the agent renews the
/// key. The caller aborts the task when the session ends.
pub(crate) fn log_key_expiry(
    raw: Option<&str>,
    api_key: &ApiKey,
) -> Option<tokio::task::JoinHandle<()>> {
    match key_expiry_log(raw, chrono::Utc::now()) {
        KeyExpiryLog::None => None,
        KeyExpiryLog::Unreadable(raw) => {
            warn!(key_expires_at = %raw, "the server gave a key expiry that is not an RFC 3339 time");
            None
        }
        KeyExpiryLog::ExpiresSoon(at) => {
            warn_key_expires_soon(at);
            None
        }
        KeyExpiryLog::ExpiresAt(at) => {
            info!(key_expires_at = %at.to_rfc3339(), "the agent's API key expires");
            let warn_at = at - chrono::Duration::days(KEY_EXPIRY_WARNING_DAYS);
            let wait = (warn_at - chrono::Utc::now()).to_std().unwrap_or_default();
            let (api_key, start_key) = (api_key.clone(), api_key.current());
            Some(tokio::spawn(async move {
                tokio::time::sleep(wait + RENEWAL_WAIT).await;
                if api_key.current() == start_key {
                    warn_key_expires_soon(at);
                }
            }))
        }
    }
}

/// CLOACINA-T-0861 / D-5: makes the new one-time keys that the server asked for
/// ([`keys_to_mint`]), and POSTs them to the server's key-pool top-up
/// endpoint. Then keeps at most [`KEY_POOL_MAX_HELD`] private keys
/// (CLOACINA-T-1172). Best-effort: after a failed top-up, the server asks
/// again on the next heartbeat.
// Cognitive complexity 36 (limit 25), 8 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn maybe_replenish_keys(session: &Session, requested: usize) {
    let fresh: Vec<EphemeralKeyEntry> = {
        let mut pool = session.key_pool.lock().await;
        let n = keys_to_mint(requested);
        if n == 0 {
            return;
        }
        let fresh = pool.mint(n);
        let dropped = pool.keep_newest(KEY_POOL_MAX_HELD);
        if dropped > 0 {
            debug!(dropped, "dropped the oldest one-time keys past the cap");
        }
        fresh
    };
    let n = fresh.len();
    let body = AgentKeyReplenishRequest {
        protocol_version: AGENT_PROTOCOL_VERSION,
        agent_id: session.agent_id.clone(),
        keys: fresh,
    };
    match session
        .http
        .post(format!("{}/v1/agent/keys", session.server))
        .bearer_auth(session.api_key.current())
        .json(&body)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let accepted = resp
                .json::<AgentKeyReplenishResponse>()
                .await
                .map(|r| r.accepted)
                .unwrap_or(0);
            debug!(minted = n, accepted, "key pool replenished");
        }
        Ok(resp) => warn!(status = %resp.status(), "key replenish non-success"),
        Err(e) => warn!(error = %e, "key replenish request failed"),
    }
}

/// Makes the keys of a new registration and keeps at most
/// [`KEY_POOL_MAX_HELD`] private keys. A register replaces the pool of the
/// server, so the keys of an earlier session go past the cap
/// (CLOACINA-T-1172). Returns the public halves.
pub(crate) async fn mint_for_register(
    key_pool: &AsyncMutex<AgentKeyPool>,
) -> Vec<EphemeralKeyEntry> {
    let mut pool = key_pool.lock().await;
    let fresh = pool.mint(KEY_POOL_TARGET);
    pool.keep_newest(KEY_POOL_MAX_HELD);
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1083: an agent logs its key's expiry at start, and warns
    /// when the key expires in less than 10 days.
    #[test]
    fn the_agent_logs_its_key_expiry_and_warns_10_days_before() {
        let now = chrono::Utc::now();
        assert_eq!(key_expiry_log(None, now), KeyExpiryLog::None);
        let in_days = |d: i64| (now + chrono::Duration::days(d)).to_rfc3339();
        assert!(matches!(
            key_expiry_log(Some(&in_days(30)), now),
            KeyExpiryLog::ExpiresAt(_)
        ));
        assert!(matches!(
            key_expiry_log(Some(&in_days(9)), now),
            KeyExpiryLog::ExpiresSoon(_)
        ));
        assert!(matches!(
            key_expiry_log(Some(&in_days(-1)), now),
            KeyExpiryLog::ExpiresSoon(_)
        ));
        assert_eq!(
            key_expiry_log(Some("next week"), now),
            KeyExpiryLog::Unreadable("next week".to_string())
        );
    }

    /// CLOACINA-T-1172: the agent makes the keys that the server's shared pool
    /// lacks, at most the target for one answer. It does this also while it
    /// holds a full pool of its own. Before, it made only
    /// `target - its own count`, so a replica that asked got nothing while the
    /// agent held 32 keys.
    #[test]
    fn the_agent_mints_what_the_server_asks_for() {
        assert_eq!(keys_to_mint(0), 0);
        assert_eq!(keys_to_mint(5), 5);
        assert_eq!(keys_to_mint(KEY_POOL_TARGET), KEY_POOL_TARGET);
        assert_eq!(keys_to_mint(1000), KEY_POOL_TARGET);
    }
}
