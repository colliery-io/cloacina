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

//! The API key of the agent, and its renewal (CLOACINA-T-1488).
//!
//! The server asks for a renewal in a heartbeat answer, when the key is due
//! for its rotation. The agent gets a new key from `POST /v1/agent/key` and
//! uses it from the next request on. It does not restart, so the work that
//! runs goes on. The new key is in the memory of the agent only.
//!
//! When the answer with the new key gets lost, the agent keeps the old key,
//! which stays valid. The next heartbeat asks again.

use std::sync::{Arc, RwLock};

use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AgentKeyRenewRequest, AgentKeyRenewResponse,
};
use tracing::{info, warn};

use super::Session;

/// The current API key. The clones share one value.
#[derive(Clone)]
pub(crate) struct ApiKey(Arc<RwLock<Value>>);

struct Value {
    key: String,
    /// The agent got this key from a renewal: its container does not start
    /// with it.
    renewed: bool,
}

impl ApiKey {
    /// The key that the agent started with.
    pub(crate) fn new(key: impl Into<String>) -> Self {
        Self(Arc::new(RwLock::new(Value {
            key: key.into(),
            renewed: false,
        })))
    }

    /// The key for a request that starts now.
    pub(crate) fn current(&self) -> String {
        self.0.read().unwrap_or_else(|e| e.into_inner()).key.clone()
    }

    /// True when the agent has renewed its key.
    pub(crate) fn is_renewed(&self) -> bool {
        self.0.read().unwrap_or_else(|e| e.into_inner()).renewed
    }

    fn renew(&self, key: String) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Value { key, renewed: true };
    }
}

/// Gets a new key from the server and uses it from now on. Best effort: after
/// a failure, the old key stays, and the next heartbeat asks again.
pub(crate) async fn renew_key(session: &Session) {
    let body = AgentKeyRenewRequest {
        protocol_version: AGENT_PROTOCOL_VERSION,
        agent_id: session.agent_id.clone(),
    };
    let sent = session
        .http
        .post(format!("{}/v1/agent/key", session.server))
        .bearer_auth(session.api_key.current())
        .json(&body)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status);
    let answer = match sent {
        Ok(resp) => resp.json::<AgentKeyRenewResponse>().await,
        Err(e) => Err(e),
    };
    match answer {
        Ok(renewed) => {
            session.api_key.renew(renewed.api_key);
            info!(
                key_expires_at = %renewed.key_expires_at,
                "the agent renewed its API key; the work that runs goes on"
            );
        }
        Err(e) => {
            warn!(error = %e, "the agent did not get a new API key; the next heartbeat tries again")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{answering_server, session};
    use std::sync::Mutex;

    /// A server that gives `clk_new` for a renewal, or 500, and records the
    /// `authorization` value of each report.
    async fn server(gives_key: bool) -> (String, Arc<Mutex<Vec<String>>>) {
        let reports = Arc::new(Mutex::new(Vec::new()));
        let seen = reports.clone();
        let url = answering_server(move |request| {
            if !request.starts_with("POST /v1/agent/key ") {
                let key = request
                    .lines()
                    .find_map(|l| l.strip_prefix("authorization: "))
                    .unwrap_or_default();
                seen.lock().unwrap().push(key.to_string());
                return (200, "{}".to_string());
            }
            let body = serde_json::json!({
                "protocol_version": AGENT_PROTOCOL_VERSION,
                "api_key": "clk_new",
                "key_expires_at": "2030-01-01T00:00:00+00:00",
            });
            (if gives_key { 200 } else { 500 }, body.to_string())
        })
        .await;
        (url, reports)
    }

    async fn report(session: &Session) {
        crate::report::report_outcome(
            &session.http,
            &session.server,
            &session.api_key,
            &crate::test_support::a_report(),
            std::time::Instant::now(),
        )
        .await;
    }

    /// A job copies the session when it starts. Its report after a renewal
    /// has the new key.
    #[tokio::test]
    async fn a_job_that_started_before_the_renewal_reports_with_the_new_key() {
        let (url, reports) = server(true).await;
        let session = session(&url);
        let job = session.clone();
        report(&job).await;
        renew_key(&session).await;
        report(&job).await;
        assert_eq!(*reports.lock().unwrap(), ["Bearer key", "Bearer clk_new"]);
        assert!(job.api_key.is_renewed());
    }

    #[tokio::test]
    async fn a_failed_renewal_keeps_the_old_key() {
        let (url, _) = server(false).await;
        let session = session(&url);
        renew_key(&session).await;
        assert_eq!(session.api_key.current(), "key");
        assert!(!session.api_key.is_renewed());
    }

    /// The answer of a heartbeat starts the renewal.
    #[tokio::test]
    async fn a_heartbeat_answer_that_asks_for_it_renews_the_key() {
        let url = answering_server(|request| {
            let body = if request.starts_with("POST /v1/agent/key ") {
                r#"{"protocol_version":1,"api_key":"clk_new","key_expires_at":"2030-01-01T00:00:00Z"}"#
            } else {
                r#"{"protocol_version":1,"renew_key":true}"#
            };
            (200, body.to_string())
        })
        .await;
        let session = session(&url);
        let task = crate::session::heartbeat::spawn_heartbeat_loop(
            session.clone(),
            std::time::Duration::from_millis(20),
        );
        let renewed = async {
            while !session.api_key.is_renewed() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), renewed)
            .await
            .expect("the key is renewed");
        task.abort();
        assert_eq!(session.api_key.current(), "clk_new");
    }
}
