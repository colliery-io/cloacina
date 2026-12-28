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

//! The heartbeat of a session.
//!
//! Each heartbeat names the push ids that the agent has in work. The server
//! renews the lease of those outbox rows, so the sweep does not push them
//! again (CLOACINA-A-0016 rule 2). A stopping agent offers no slot
//! (CLOACINA-T-1029). A heartbeat answer can ask for more one-time keys
//! (see [`super::keys`]) and for a renewal of the API key (`super::api_key`).
//! A 404 ends the session (CLOACINA-T-1176).

use std::sync::atomic::Ordering;
use std::time::Duration;

use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AgentHeartbeatRequest, AgentHeartbeatResponse,
};
use tracing::{debug, warn};

use super::Session;
use super::api_key::renew_key;
use super::keys::maybe_replenish_keys;
use super::push::push_registry;
use crate::{drain, worker};

/// Why the heartbeat task of a session ended (CLOACINA-T-1176).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeartbeatEnd {
    /// The server answered 404: it has no row for this agent.
    SessionLost {
        /// The server took a heartbeat of this session before.
        taken_before: bool,
    },
}

/// The error of a session that the server lost (CLOACINA-T-1176).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionLost {
    /// The server took a heartbeat of this session before.
    pub(crate) taken_before: bool,
}

impl std::fmt::Display for SessionLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server does not know this agent's session")
    }
}

impl std::error::Error for SessionLost {}

pub(crate) fn session_lost(err: &anyhow::Error) -> Option<SessionLost> {
    err.downcast_ref::<SessionLost>().copied()
}

/// Starts the heartbeat task of `session`, one heartbeat each `interval`.
/// The task ends only when the server answers 404 (CLOACINA-T-1176); the
/// caller aborts it when the session ends in another way.
pub(crate) fn spawn_heartbeat_loop(
    session: Session,
    interval: Duration,
) -> tokio::task::JoinHandle<HeartbeatEnd> {
    tokio::spawn(async move {
        let Session {
            ref http,
            ref api_key,
            ref agent_id,
            max_concurrency,
            ref in_flight,
            ..
        } = session;
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let url = format!("{}/v1/agent/heartbeat", session.server);
        let mut taken_before = false;
        loop {
            ticker.tick().await;
            let n = in_flight.load(Ordering::SeqCst);
            // CLOACINA-T-1126: the worker counts since the last heartbeat the
            // server took; put back when this one is not taken.
            let warm = worker::settings().warm.clone();
            let body = AgentHeartbeatRequest {
                protocol_version: AGENT_PROTOCOL_VERSION,
                agent_id: agent_id.clone(),
                in_flight: n,
                // CLOACINA-T-1029: a stopping agent offers no slot.
                available_capacity: if drain::draining() {
                    0
                } else {
                    max_concurrency.saturating_sub(n)
                },
                in_flight_push_ids: push_registry().in_work_ids(),
                worker_counts: warm.take_counts(),
            };
            let sent = http
                .post(&url)
                .bearer_auth(api_key.current())
                .json(&body)
                .send()
                .await;
            if !matches!(&sent, Ok(resp) if resp.status().is_success())
                && let Some(counts) = &body.worker_counts
            {
                warm.restore_counts(counts);
            }
            match sent {
                Ok(resp) if resp.status().is_success() => {
                    debug!(in_flight = n, "heartbeat ok");
                    taken_before = true;
                    // CLOACINA-T-0861 / D-5 — honor the server's replenish signal:
                    // it is what the shared pool lacks (CLOACINA-T-1172).
                    let Ok(answer) = resp.json::<AgentHeartbeatResponse>().await else {
                        continue;
                    };
                    // CLOACINA-T-1488: before the one-time keys, so that they
                    // go out under the new key.
                    if answer.renew_key {
                        renew_key(&session).await;
                    }
                    if answer.replenish_keys > 0 {
                        maybe_replenish_keys(&session, answer.replenish_keys as usize).await;
                    }
                }
                // CLOACINA-T-1176: 404 is the server's answer for an agent it
                // has no row for (evicted by the liveness sweep, for example
                // after a Postgres outage). The session is lost: end it, so
                // the reconnect loop registers again. Another status (a 500
                // while Postgres is away) keeps the session.
                Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                    let text = resp.text().await.unwrap_or_default();
                    let code = serde_json::from_str::<serde_json::Value>(&text)
                        .ok()
                        .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(String::from));
                    warn!(
                        url = %url,
                        agent_id = %agent_id,
                        code = code.as_deref().unwrap_or("none"),
                        "heartbeat 404: the server does not know this agent's session; \
                         closing the session and registering again"
                    );
                    break HeartbeatEnd::SessionLost { taken_before };
                }
                // CLOACINA-T-1488: a person revoked the renewed key. The register
                // of the next session decides what follows.
                Ok(resp)
                    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
                        && api_key.is_renewed() =>
                {
                    warn!("heartbeat 401: the server refuses the renewed API key");
                    break HeartbeatEnd::SessionLost { taken_before };
                }
                Ok(resp) => warn!(status = %resp.status(), "heartbeat non-success"),
                Err(e) => warn!(error = %e, "heartbeat request failed"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{result_server, session};

    fn heartbeat_task(server: String) -> tokio::task::JoinHandle<HeartbeatEnd> {
        spawn_heartbeat_loop(session(&server), Duration::from_millis(20))
    }

    /// The server answers 404 when it has no row for the agent. The
    /// heartbeat task stops and says that the server lost the session.
    #[tokio::test]
    async fn a_heartbeat_answered_404_ends_the_heartbeat_task() {
        let (server, hits) = result_server(vec![404]).await;
        let ended = tokio::time::timeout(Duration::from_secs(3), heartbeat_task(server)).await;
        assert!(
            ended.is_ok(),
            "the task still sends heartbeats after {} answers of 404",
            hits.load(Ordering::SeqCst)
        );
        assert_eq!(
            ended.unwrap().expect("the task does not panic"),
            HeartbeatEnd::SessionLost {
                taken_before: false
            }
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "one heartbeat, then it stops"
        );
    }

    /// The task reports a heartbeat that the server took before the 404. So
    /// the reconnect loop starts its backoff from the minimum.
    #[tokio::test]
    async fn a_404_after_taken_heartbeats_says_so() {
        let (server, _hits) = result_server(vec![200, 200, 404]).await;
        let ended = tokio::time::timeout(Duration::from_secs(3), heartbeat_task(server))
            .await
            .expect("the task ends")
            .expect("the task does not panic");
        assert_eq!(ended, HeartbeatEnd::SessionLost { taken_before: true });
    }

    /// A 500 (Postgres away) is not a lost session: the task goes on.
    #[tokio::test]
    async fn a_heartbeat_answered_500_does_not_end_the_session() {
        let (server, hits) = result_server(vec![500]).await;
        let task = heartbeat_task(server);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!task.is_finished(), "a 500 must not end the session");
        assert!(hits.load(Ordering::SeqCst) >= 2);
        task.abort();
    }
}
