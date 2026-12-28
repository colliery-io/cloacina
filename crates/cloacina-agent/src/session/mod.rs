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

//! The session of the agent with the server: register, the delivery socket,
//! the heartbeat and the one-time keys.
//!
//! - `api_key`: the API key of the agent, which can change while it runs.
//! - [`connect`]: the reconnect loop, and one session (register, ticket,
//!   socket).
//! - [`heartbeat`]: the heartbeat of a session. It renews the lease of each
//!   push in work (CLOACINA-A-0016 rule 2) and ends the session when the
//!   server lost it.
//! - [`keys`]: the one-time keys of the secrets and the expiry of the API key.
//! - [`receive`]: the frames that the server sends on the socket.
//! - [`push`]: the push ids in work and done (CLOACINA-A-0016 rule 3).

mod api_key;
pub(crate) mod connect;
pub(crate) mod heartbeat;
pub(crate) mod keys;
pub(crate) mod push;
pub(crate) mod receive;

pub(crate) use api_key::ApiKey;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use cloacina::security::AgentKeyPool;
use tokio::sync::Mutex as AsyncMutex;

use crate::config::Config;

/// What the agent holds for the life of its process. Each session uses it.
pub(crate) struct Agent {
    /// The settings of the agent.
    pub(crate) config: Config,
    /// The API key. It changes when the agent renews it (CLOACINA-T-1488).
    pub(crate) api_key: ApiKey,
    /// The HTTP client, with the CA file of `--ca-file` when there is one.
    pub(crate) http: reqwest::Client,
    /// The TLS connector of the socket, with the same CA file.
    pub(crate) ws_connector: Option<tokio_tungstenite::Connector>,
    /// The base URL of the server, with no `/` at the end.
    pub(crate) server: String,
    /// The target triple that the agent gives at registration.
    pub(crate) target_triple: String,
    /// The packets in flight. The count stays across sessions: a task that
    /// runs when the socket drops counts in the next session too.
    pub(crate) in_flight: Arc<AtomicU32>,
    /// The directory of the artifact cache.
    pub(crate) cache_dir: Arc<PathBuf>,
    /// The one-time keys of the secrets (CLOACINA-T-0861). The pool stays
    /// across sessions: a task that unwraps its secrets when the socket drops
    /// keeps its key.
    pub(crate) key_pool: Arc<AsyncMutex<AgentKeyPool>>,
}

/// What the frame handlers, the reports and the jobs of one session need.
/// That is the server, the agent id of the session and the shared state of
/// the agent.
#[derive(Clone)]
pub(crate) struct Session {
    /// The HTTP client.
    pub(crate) http: reqwest::Client,
    /// The base URL of the server.
    pub(crate) server: String,
    /// The API key of the agent. Each request reads the current value: a task
    /// can end long after the agent renewed the key (CLOACINA-T-1488).
    pub(crate) api_key: ApiKey,
    /// The agent id that the server registered for this session.
    pub(crate) agent_id: String,
    /// The target triple of the agent.
    pub(crate) target_triple: String,
    /// The most packets in flight.
    pub(crate) max_concurrency: u32,
    /// The packets in flight (see [`Agent::in_flight`]).
    pub(crate) in_flight: Arc<AtomicU32>,
    /// The directory of the artifact cache.
    pub(crate) cache_dir: Arc<PathBuf>,
    /// The one-time keys of the secrets (see [`Agent::key_pool`]).
    pub(crate) key_pool: Arc<AsyncMutex<AgentKeyPool>>,
}

impl Session {
    /// The session of `agent` under the agent id `agent_id`.
    pub(crate) fn new(agent: &Agent, agent_id: &str) -> Self {
        Self {
            http: agent.http.clone(),
            server: agent.server.clone(),
            api_key: agent.api_key.clone(),
            agent_id: agent_id.to_string(),
            target_triple: agent.target_triple.clone(),
            max_concurrency: agent.config.max_concurrency,
            in_flight: agent.in_flight.clone(),
            cache_dir: agent.cache_dir.clone(),
            key_pool: agent.key_pool.clone(),
        }
    }
}
