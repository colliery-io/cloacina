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

//! The reconnect loop of the agent, and one session with the server.
//!
//! A session registers the agent, starts its heartbeat, mints a ticket and
//! opens the delivery socket. The session ends when the socket closes, or
//! when a heartbeat finds that the server lost the session (CLOACINA-T-1176).
//! Then the loop registers again under the same agent id (CLOACINA-T-1050).
//! The state of the agent ([`Agent`]) stays across sessions: the packets in
//! flight, the one-time keys and the push ids. So the work of a session that
//! ended still reports and acks in the next session (CLOACINA-A-0016).

use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use cloacina::fleet::POLL_JOB_CAPABILITY;
use cloacina::security::AgentKeyPool;
use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AGENT_RECIPIENT_PREFIX, AgentRegisterRequest, AgentRegisterResponse,
    EphemeralKeyEntry, host_target_triple,
};
use tokio::sync::Mutex as AsyncMutex;
use tracing::{error, info, warn};

use super::heartbeat::{HeartbeatEnd, SessionLost, session_lost, spawn_heartbeat_loop};
use super::keys::{log_key_expiry, mint_for_register};
use super::receive::receive_loop;
use super::{Agent, ApiKey, Session};
use crate::config::{Config, agent_totals, offered_memory, reserved_memory, worker_settings_from};
use crate::{drain, tls, worker};

/// The shortest wait of the reconnect loop.
const RECONNECT_BACKOFF_MIN: Duration = Duration::from_secs(1);
/// The longest wait of the reconnect loop.
const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// How long the agent waits before it registers again after the server
/// refused its release (CLOACINA-T-1086). The agent does not exit: an
/// operator can upgrade the server while the agent waits.
const VERSION_REFUSED_RETRY: Duration = Duration::from_secs(60);

/// A register that the server answered with an error, with the server's
/// code and message (CLOACINA-T-1086). Before, the agent dropped the body,
/// and the log had only the status.
#[derive(Debug)]
struct RegisterRefused {
    status: reqwest::StatusCode,
    code: Option<String>,
    message: String,
}

impl std::fmt::Display for RegisterRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the server refused the register ({}, {}): {}",
            self.status.as_u16(),
            self.code.as_deref().unwrap_or("no code"),
            self.message
        )
    }
}

impl std::error::Error for RegisterRefused {}

impl RegisterRefused {
    /// Reads the error body of the server (`{"error": …, "code": …}`). The
    /// function keeps a body of another shape as text.
    fn from_body(status: reqwest::StatusCode, body: &str) -> Self {
        let json: Option<serde_json::Value> = serde_json::from_str(body).ok();
        let field = |name: &str| {
            json.as_ref()
                .and_then(|v| v.get(name))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        Self {
            status,
            code: field("code"),
            message: field("error").unwrap_or_else(|| body.trim().to_string()),
        }
    }

    fn is_version_refusal(&self) -> bool {
        self.code.as_deref() == Some(cloacina::fleet::version::AGENT_VERSION_UNSUPPORTED)
    }
}

/// Whether a session error is the server's refusal of this agent's release.
fn is_version_refusal(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<RegisterRefused>()
            .is_some_and(RegisterRefused::is_version_refusal)
    })
}

/// Runs the agent: the checks and the setup of the start, then the reconnect
/// loop. It returns an error of the start. The loop ends only when the server
/// refuses a renewed API key and the agent has no work (CLOACINA-T-1488). That
/// key was in memory only. The container starts again with the key that the
/// actuator gives it.
///
/// A WS drop, or a restart of the server that forgets the registration, does
/// not stop the agent. It registers again and connects again with a capped
/// exponential backoff. A session that connected resets the backoff. Repeated
/// failures (the server is still down) back off up to
/// [`RECONNECT_BACKOFF_MAX`].
///
/// CLOACINA-T-1050: the agent keeps one id for the life of the process. The
/// first register gets it (the `--agent-id` given, or one that the server
/// gives). Each later session registers with it again. The server takes a
/// result only from a registered agent. So a task that still runs when the
/// socket drops must report under an id that stays registered.
// Cognitive complexity 31 (limit 25), 10 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn run(config: Config) -> Result<()> {
    let agent = start_agent(config)?;
    let mut session_agent_id: Option<String> = agent.config.agent_id.clone();
    let mut backoff = RECONNECT_BACKOFF_MIN;
    loop {
        match connect_and_serve(&agent, &mut session_agent_id).await {
            Ok(()) => {
                // We had a live session that then ended — reconnect promptly.
                info!("substrate WS session ended — reconnecting");
                backoff = RECONNECT_BACKOFF_MIN;
                tokio::time::sleep(RECONNECT_BACKOFF_MIN).await;
            }
            // CLOACINA-T-1176: the server lost the session (the heartbeat
            // logged why). Register again with the backoff. It starts again
            // from the minimum when the server took a heartbeat of the lost
            // session; a 404 on every heartbeat (a proxy, a wrong URL) makes
            // it grow.
            Err(e) if session_lost(&e).is_some() => {
                if session_lost(&e).is_some_and(|lost| lost.taken_before) {
                    backoff = RECONNECT_BACKOFF_MIN;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(RECONNECT_BACKOFF_MAX);
            }
            // CLOACINA-T-1086: the server does not accept this agent's
            // release. Its message names both releases. Try again slowly.
            Err(e) if is_version_refusal(&e) => {
                error!(
                    error = %format!("{e:#}"),
                    retry_seconds = VERSION_REFUSED_RETRY.as_secs(),
                    agent_version = cloacina::fleet::version::RELEASE,
                    "the server refused this agent's release; registering again later"
                );
                tokio::time::sleep(VERSION_REFUSED_RETRY).await;
            }
            Err(e)
                if agent.api_key.is_renewed()
                    && is_key_refused(&e)
                    && agent.in_flight.load(std::sync::atomic::Ordering::SeqCst) == 0 =>
            {
                return Err(e).context(
                    "the server refuses the renewed API key; the agent ends, to start with the \
                     key of its environment",
                );
            }
            Err(e) => {
                // `{:#}`: the whole chain, so the server's message is in the
                // log (CLOACINA-T-1086).
                warn!(
                    error = %format!("{e:#}"),
                    backoff_seconds = backoff.as_secs(),
                    "agent session failed to establish — backing off before retry"
                );
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(RECONNECT_BACKOFF_MAX);
            }
        }
    }
}

/// The checks and the setup of the start, before the first connection. A
/// bad setting stops the start. The agent installs its worker settings and
/// starts the drain on SIGTERM here (CLOACINA-T-1029).
fn start_agent(config: Config) -> Result<Agent> {
    // CLOACINA-T-1027: a bad total stops the start, before any connection.
    agent_totals(config.cpu.as_deref(), config.memory.as_deref())?;
    let server = config.server.trim_end_matches('/').to_string();
    // CLOACINA-T-1069: a CA file that cannot be used stops the start.
    let extra_roots = tls::ExtraRoots::load(config.ca_file.as_deref())?;
    if !extra_roots.is_empty() {
        info!(
            ca_file = ?config.ca_file,
            certificates = extra_roots.len(),
            "trusting the CA file in addition to the system roots"
        );
    }
    let http = extra_roots.http_client()?;
    let ws_connector = extra_roots.ws_connector();

    // CLOACINA-T-1398: the extra CA bundle of WASM plugins, for tasks that
    // run in this process and, by its path, for the workers. A bundle that
    // cannot be used stops the start.
    if let Some(bundle) =
        cloacina::registry::loader::extra_ca::install_from_path(config.extra_ca_bundle.as_deref())
            .map_err(|e| anyhow::anyhow!("--extra-ca-bundle / CLOACINA_EXTRA_CA_BUNDLE: {e}"))?
    {
        info!(
            extra_ca_bundle = ?bundle.path(),
            certificates = bundle.len(),
            "WASM plugins trust the extra CA bundle for wasi:http"
        );
    }

    // Install the PyO3 Python runtime so the agent can load Python-packaged
    // workflows (not just Rust cdylibs). Idempotent. (CLOACINA-T-0716)
    cloacina_python::install();

    let target_triple = config
        .target_triple_override
        .clone()
        .unwrap_or_else(host_target_triple);

    let cache_dir = config
        .cache_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("cloacina-agent-cache"));
    std::fs::create_dir_all(&cache_dir)
        .with_context(|| format!("create cache dir {:?}", cache_dir))?;
    info!(cache_dir = ?cache_dir, "artifact cache directory");
    // CLOACINA-T-1028: how workers are started and held. A bad setting stops
    // the start. Worker directories that an agent with this process id left
    // behind (a container that started again) are removed.
    let settings = worker_settings_from(&config, &cache_dir)?;
    let _ = std::fs::remove_dir_all(&settings.work_root);
    worker::install_settings(settings);

    // Process-wide in-flight counter — survives across reconnect sessions so a
    // task still running when the WS drops is still counted on reconnect.
    let in_flight = Arc::new(AtomicU32::new(0));

    // CLOACINA-T-1029: on SIGTERM the agent drains and exits. The reconnect
    // loop keeps running meanwhile, so reports and acks still go out.
    drain::spawn_on_sigterm(in_flight.clone(), Duration::from_secs(config.drain_seconds));

    Ok(Agent {
        api_key: ApiKey::new(config.api_key.clone()),
        config,
        http,
        ws_connector,
        server,
        target_triple,
        in_flight,
        cache_dir: Arc::new(cache_dir),
        // CLOACINA-T-0861 / D-5 — process-wide one-time ephemeral key pool.
        // Shared across reconnect sessions and per-packet workers: a task still
        // unwrapping secrets when the WS drops must keep the private key it
        // needs, and each register/replenish mints fresh keys into this pool.
        key_pool: Arc::new(AsyncMutex::new(AgentKeyPool::new())),
    })
}

/// One session: register, connect, serve. Returns `Ok(())` when a live WS
/// session ends, and the caller connects again at once. Returns
/// [`SessionLost`] when a heartbeat finds that the server no longer knows the
/// session (CLOACINA-T-1176). Returns `Err` when the function cannot make the
/// session, and the caller backs off. The function aborts the heartbeat task
/// of the session on each exit path, so the task never outlives its
/// registration.
async fn connect_and_serve(agent: &Agent, session_agent_id: &mut Option<String>) -> Result<()> {
    // ── 1. Register (each session — the server may have restarted and
    //       forgotten us).
    let register_resp = register_session(agent, session_agent_id).await?;
    let agent_id = register_resp.agent_id.clone();
    // CLOACINA-T-1083: when the key expires, and a warning before it.
    let expiry_warning = log_key_expiry(register_resp.key_expires_at.as_deref(), &agent.api_key);
    let session = Session::new(agent, &agent_id);

    // ── 2. Spawn the heartbeat task for THIS session. It also carries the D-5
    //       key-pool top-up: each heartbeat response may ask the agent to
    //       replenish.
    let mut heartbeat = spawn_heartbeat_loop(
        session.clone(),
        Duration::from_secs(register_resp.heartbeat_interval_seconds.max(1) as u64),
    );

    // ── 3+4. Mint a ticket, connect, and serve. Bundled so the heartbeat is
    //         aborted on any early exit (mint/connect failure or loop end).
    // CLOACINA-T-1176: the session also ends when the heartbeat finds that
    // the server lost it. The socket can stay open then (its replica keeps
    // it), so the socket alone would never end the session.
    let result = tokio::select! {
        result = serve(agent, session) => result,
        ended = &mut heartbeat => match ended {
            Ok(HeartbeatEnd::SessionLost { taken_before }) => {
                Err(anyhow::Error::new(SessionLost { taken_before }))
            }
            Err(e) => Err(anyhow!("heartbeat task ended: {e}")),
        },
    };

    heartbeat.abort();
    if let Some(task) = expiry_warning {
        task.abort();
    }
    result
}

/// The register of a session. It makes a new batch of one-time keys and
/// sends their public halves as a pool (CLOACINA-T-0861). The private halves
/// stay in the key pool of the agent. The server uses one key for each
/// dispatch with secrets and names its `key_id` in the work packet. A leaked
/// key exposes at most one execution.
///
/// The id is the id of the earlier sessions of this process, if there was
/// one. The server lets the key that holds an agent id register it again.
/// The function sets `session_agent_id` to the id that the server registered.
async fn register_session(
    agent: &Agent,
    session_agent_id: &mut Option<String>,
) -> Result<AgentRegisterResponse> {
    let config = &agent.config;
    let ephemeral_key_pool = mint_for_register(&agent.key_pool).await;
    let capabilities = capabilities(config);
    // CLOACINA-T-1027: the agent's total CPU and memory, when it was given
    // them. The server places tasks by their requests against these.
    // CLOACINA-T-1028: the memory it reports is what it offers to tasks, its
    // total less its own share.
    let (cpu_millis, memory_total) = agent_totals(config.cpu.as_deref(), config.memory.as_deref())?;
    let memory_bytes = offered_memory(memory_total, reserved_memory(&config.reserved_memory)?)?;
    let register_resp = match register(
        agent,
        session_agent_id,
        &capabilities,
        ephemeral_key_pool,
        cpu_millis,
        memory_bytes,
    )
    .await
    {
        Ok(resp) => resp,
        Err(e) => {
            // 409: another key holds the id now (the row of this agent was
            // removed while it was away, and the id was registered again).
            // An id the server assigned is dropped, and the next try gets a
            // new one. An id the operator chose is kept: the operator decides.
            if config.agent_id.is_none() && is_agent_id_taken(&e) {
                *session_agent_id = None;
            }
            return Err(e).context("agent register failed");
        }
    };
    *session_agent_id = Some(register_resp.agent_id.clone());
    info!(
        agent_id = %register_resp.agent_id,
        target_triple = %agent.target_triple,
        max_concurrency = config.max_concurrency,
        cpu_millis = ?cpu_millis,
        memory_bytes = ?memory_bytes,
        heartbeat_interval_seconds = register_resp.heartbeat_interval_seconds,
        "agent registered with server"
    );
    Ok(register_resp)
}

/// The capabilities that the agent registers: those of `--capabilities`, the
/// pool, and the job kinds that this agent runs.
fn capabilities(config: &Config) -> Vec<String> {
    // CLOACINA-T-1021: the agent's pool is registered as the capability
    // `pool:<name>`. With no pool the server counts the agent in `default`.
    let mut capabilities = config.capabilities.clone();
    if let Some(pool) = config.pool.as_deref().filter(|p| !p.is_empty()) {
        capabilities.push(format!("pool:{pool}"));
    }
    // CLOACINA-T-1077: this agent runs poll packets. The server sends a poll
    // only to an agent that says so.
    if !capabilities.iter().any(|c| c == POLL_JOB_CAPABILITY) {
        capabilities.push(POLL_JOB_CAPABILITY.to_string());
    }
    // CLOACINA-T-1318: and reactors, each in a worker process of its own.
    // CLOACINA-T-1488: and this agent renews its API key with no restart.
    let renews = cloacina_fleet_protocol::RENEW_KEY_CAPABILITY;
    if !capabilities.iter().any(|c| c == renews) {
        capabilities.push(renews.to_string());
    }
    if cfg!(unix)
        && !capabilities
            .iter()
            .any(|c| c == cloacina::fleet::REACTOR_JOB_CAPABILITY)
    {
        capabilities.push(cloacina::fleet::REACTOR_JOB_CAPABILITY.to_string());
    }
    capabilities
}

/// Mints a ticket, opens the delivery socket of the session and serves the
/// socket until it closes.
async fn serve(agent: &Agent, session: Session) -> Result<()> {
    let ticket = mint_ws_ticket(&agent.http, &agent.server, &agent.api_key)
        .await
        .context("mint WS ticket")?;
    let ws_url = ws_url_for(&agent.server, &session.agent_id, &ticket)?;
    info!(ws_url = %without_query(&ws_url), "connecting to substrate delivery WS");
    // With `--ca-file` the connector trusts that CA too (CLOACINA-T-1069).
    let (stream, _resp) = tokio_tungstenite::connect_async_tls_with_config(
        &ws_url,
        None,
        false,
        agent.ws_connector.clone(),
    )
    .await
    .with_context(|| format!("WS connect to {}", without_query(&ws_url)))?;
    info!(agent_id = %session.agent_id, "substrate WS connected");
    receive_loop(stream, session).await
}

/// Whether a register failed because the API key is not valid any more: 401.
fn is_key_refused(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<RegisterRefused>()
            .is_some_and(|e| e.status == reqwest::StatusCode::UNAUTHORIZED)
    })
}

/// Whether a register failed because another key holds the agent id (the
/// server answers 409, CLOACINA-T-1051).
fn is_agent_id_taken(err: &anyhow::Error) -> bool {
    err.downcast_ref::<RegisterRefused>()
        .is_some_and(|e| e.status == reqwest::StatusCode::CONFLICT)
}

/// POSTs the register of `agent` under `agent_id`. A refusal of the server
/// is a [`RegisterRefused`] with the code and the message of the server.
async fn register(
    agent: &Agent,
    agent_id: &Option<String>,
    capabilities: &[String],
    ephemeral_key_pool: Vec<EphemeralKeyEntry>,
    cpu_millis: Option<u64>,
    memory_bytes: Option<u64>,
) -> Result<AgentRegisterResponse> {
    let body = AgentRegisterRequest {
        protocol_version: AGENT_PROTOCOL_VERSION,
        agent_id: agent_id.clone(),
        max_concurrency: agent.config.max_concurrency,
        target_triple: agent.target_triple.clone(),
        capabilities: capabilities.to_vec(),
        // CLOACINA-T-0861 / D-5 — advertise the one-time key POOL. The private
        // halves stay in the process `key_pool` and never leave. The single-key
        // field is retired in favor of the pool.
        ephemeral_public_key: None,
        ephemeral_key_pool,
        cpu_millis,
        memory_bytes,
        // CLOACINA-T-1086: the server checks the release and matches work on
        // the plugin interface version.
        agent_version: Some(cloacina::fleet::version::RELEASE.to_string()),
        plugin_interface_version: Some(cloacina::fleet::PLUGIN_INTERFACE_VERSION),
    };
    let resp = agent
        .http
        .post(format!("{}/v1/agent/register", agent.server))
        .bearer_auth(agent.api_key.current())
        .json(&body)
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        // Keep the server's code and message (CLOACINA-T-1086).
        let text = resp.text().await.unwrap_or_default();
        return Err(RegisterRefused::from_body(status, &text).into());
    }
    Ok(resp.json().await?)
}

/// Gets a ticket for the delivery socket from `POST /v1/auth/ws-ticket`.
async fn mint_ws_ticket(http: &reqwest::Client, server: &str, api_key: &ApiKey) -> Result<String> {
    let resp: serde_json::Value = http
        .post(format!("{}/v1/auth/ws-ticket", server))
        .bearer_auth(api_key.current())
        .json(&serde_json::json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    resp.get("ticket")
        .and_then(|t| t.as_str())
        .map(String::from)
        .ok_or_else(|| anyhow!("ws-ticket response missing `ticket`: {}", resp))
}

/// The URL of the delivery socket of `agent_id`, with the ticket as its query.
fn ws_url_for(server: &str, agent_id: &str, ticket: &str) -> Result<String> {
    let trimmed = server.trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{}", rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{}", rest)
    } else {
        bail!("server must start with http:// or https://: {}", server);
    };
    let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, agent_id);
    // `:` is unreserved in RFC 3986 path segments but encode for resilience.
    let recipient_enc = recipient.replace(':', "%3A");
    Ok(format!(
        "{}/v1/ws/delivery/{}?token={}",
        ws_base, recipient_enc, ticket
    ))
}

/// The URL with no query, for logs and error text. The query of the delivery
/// WebSocket URL is `?token=<ticket>`, a credential (CLOACINA-T-1040).
fn without_query(url: &str) -> &str {
    url.split_once('?').map_or(url, |(base, _)| base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{empty_key_pool, result_server, tempdir};
    use futures_util::StreamExt;
    use std::sync::atomic::Ordering;

    /// An agent of `server` with the key `key` and the triple `any-triple`.
    fn test_agent(server: &str) -> Agent {
        Agent {
            api_key: ApiKey::new("key"),
            config: Config {
                api_key: "key".to_string(),
                ..Config::for_test(server)
            },
            http: reqwest::Client::new(),
            ws_connector: None,
            server: server.to_string(),
            target_triple: "any-triple".to_string(),
            in_flight: Arc::new(AtomicU32::new(0)),
            cache_dir: Arc::new(tempdir()),
            key_pool: empty_key_pool(),
        }
    }

    /// CLOACINA-T-1051: the server answers 409 to a register for an agent id
    /// that another key holds. The agent tells that from any other failure,
    /// so it can drop an id the server assigned and get a new one.
    #[tokio::test]
    async fn a_refused_agent_id_is_told_from_other_register_failures() {
        async fn try_register(status: u16) -> anyhow::Error {
            let (server, _hits) = result_server(vec![status]).await;
            register(
                &test_agent(&server),
                &Some("agent-a".to_string()),
                &[],
                Vec::new(),
                None,
                None,
            )
            .await
            .expect_err("the register fails")
        }
        assert!(is_agent_id_taken(&try_register(409).await));
        assert!(!is_agent_id_taken(&try_register(403).await));
        assert!(!is_agent_id_taken(&try_register(500).await));
    }

    /// CLOACINA-T-1086: when the server refuses a register for the agent's
    /// release, the error keeps the server's code and message. They pass
    /// through the context that the session adds. The log line of the error
    /// shows the message with both releases.
    #[test]
    fn a_version_refusal_keeps_the_servers_message() {
        let body = r#"{"error":"agent 0.12.3 is older than this server accepts (0.13 or 0.14; server 0.14.1): upgrade the agent","code":"agent_version_unsupported"}"#;
        let refused = RegisterRefused::from_body(reqwest::StatusCode::BAD_REQUEST, body);
        assert!(refused.is_version_refusal());
        let err = anyhow::Error::from(refused).context("agent register failed");
        assert!(is_version_refusal(&err));
        assert!(!is_agent_id_taken(&err));
        let logged = format!("{err:#}");
        assert!(
            logged.contains("0.12.3") && logged.contains("0.14.1"),
            "{logged}"
        );
        assert!(logged.contains("agent_version_unsupported"), "{logged}");

        // Another 400, and a body that is not JSON, are not a version refusal.
        let other = RegisterRefused::from_body(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"bad","code":"protocol_version_mismatch"}"#,
        );
        assert!(!other.is_version_refusal());
        let text = RegisterRefused::from_body(reqwest::StatusCode::BAD_GATEWAY, "upstream down");
        assert_eq!(text.message, "upstream down");
        assert!(!is_version_refusal(&anyhow::Error::from(text)));
    }

    #[test]
    fn ws_url_for_handles_https_and_http() {
        let url = ws_url_for("https://api.example.com:8443", "abc-123", "tk").unwrap();
        assert_eq!(
            url,
            "wss://api.example.com:8443/v1/ws/delivery/agent%3Aabc-123?token=tk"
        );
        let url = ws_url_for("http://localhost:8080/", "abc", "tk").unwrap();
        assert_eq!(
            url,
            "ws://localhost:8080/v1/ws/delivery/agent%3Aabc?token=tk"
        );
    }

    #[test]
    fn without_query_removes_the_ticket_from_the_ws_url() {
        let url = ws_url_for("https://api.example.com:8443", "abc-123", "tk-secret").unwrap();
        let logged = without_query(&url);
        assert_eq!(
            logged,
            "wss://api.example.com:8443/v1/ws/delivery/agent%3Aabc-123"
        );
        assert!(!logged.contains("token"));
        assert!(!logged.contains("tk-secret"));
        // A URL with no query is unchanged.
        assert_eq!(
            without_query("ws://localhost:8080/v1/x"),
            "ws://localhost:8080/v1/x"
        );
    }

    #[test]
    fn ws_url_for_rejects_unsupported_scheme() {
        assert!(ws_url_for("ftp://x", "y", "z").is_err());
    }

    // ── CLOACINA-T-1176: a heartbeat answered 404 starts a new session ───

    /// Read one HTTP request: the head and the body the head announces.
    async fn read_request(sock: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(read) = sock.read(&mut chunk).await {
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
            if let Some(head_end) = text.find("\r\n\r\n") {
                let want = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buf.len() >= head_end + 4 + want {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    /// A stand-in server for whole sessions. It takes a register and records
    /// its body. It gives a socket ticket, and holds the delivery socket open
    /// until the agent closes it. It answers the first `lost_beats`
    /// heartbeats with the server's 404 for an unknown agent, then 200. It
    /// sends a 404 only while a delivery socket is open.
    struct SessionServer {
        url: String,
        registers: Arc<std::sync::Mutex<Vec<String>>>,
        heartbeats: Arc<AtomicU32>,
        /// Delivery socket requests (a GET) the server read.
        socket_requests: Arc<AtomicU32>,
        /// Delivery sockets whose handshake finished.
        sockets_opened: Arc<AtomicU32>,
        sockets_closed: Arc<AtomicU32>,
    }

    async fn session_server(lost_beats: u32) -> SessionServer {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let registers = Arc::new(std::sync::Mutex::new(Vec::new()));
        let heartbeats = Arc::new(AtomicU32::new(0));
        let sockets_closed = Arc::new(AtomicU32::new(0));
        let (regs, beats, closed) = (
            registers.clone(),
            heartbeats.clone(),
            sockets_closed.clone(),
        );
        let socket_requests = Arc::new(AtomicU32::new(0));
        let sockets_opened = Arc::new(AtomicU32::new(0));
        let (gets, opened) = (socket_requests.clone(), sockets_opened.clone());
        // CLOACINA-T-1264: the count of open sockets, for the heartbeats
        // that wait for one.
        let open_now = Arc::new(tokio::sync::watch::Sender::new(0u32));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let (regs, beats, closed) = (regs.clone(), beats.clone(), closed.clone());
                let (gets, opened, open_now) = (gets.clone(), opened.clone(), open_now.clone());
                tokio::spawn(async move {
                    // The delivery socket is the one GET.
                    let mut first = [0u8; 4];
                    loop {
                        match sock.peek(&mut first).await {
                            Ok(n) if n >= 4 => break,
                            Ok(0) | Err(_) => return,
                            Ok(_) => tokio::task::yield_now().await,
                        }
                    }
                    if &first == b"GET " {
                        gets.fetch_add(1, Ordering::SeqCst);
                        let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await else {
                            return;
                        };
                        opened.fetch_add(1, Ordering::SeqCst);
                        open_now.send_modify(|n| *n += 1);
                        while let Some(Ok(_)) = ws.next().await {}
                        closed.fetch_add(1, Ordering::SeqCst);
                        open_now.send_modify(|n| *n -= 1);
                        return;
                    }
                    let request = read_request(&mut sock).await;
                    let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                    let (status, body) = match path.as_str() {
                        "/v1/agent/register" => {
                            regs.lock().unwrap().push(request.clone());
                            (
                                200,
                                serde_json::json!({
                                    "protocol_version": AGENT_PROTOCOL_VERSION,
                                    "agent_id": "agent-1176",
                                    "heartbeat_interval_seconds": 1,
                                })
                                .to_string(),
                            )
                        }
                        "/v1/auth/ws-ticket" => (200, r#"{"ticket":"t"}"#.to_string()),
                        "/v1/agent/heartbeat" => {
                            if beats.fetch_add(1, Ordering::SeqCst) < lost_beats {
                                // The case under test: the server loses a
                                // session whose delivery socket is open. The
                                // agent's first heartbeat goes out before it
                                // opens its socket, so the answer waits for
                                // the socket (CLOACINA-T-1264).
                                let _ = open_now.subscribe().wait_for(|n| *n > 0).await;
                                (
                                    404,
                                    r#"{"error":"agent not registered: agent-1176 (re-register)","code":"agent_not_registered"}"#
                                        .to_string(),
                                )
                            } else {
                                (
                                    200,
                                    serde_json::json!({
                                        "protocol_version": AGENT_PROTOCOL_VERSION,
                                        "replenish_keys": 0,
                                    })
                                    .to_string(),
                                )
                            }
                        }
                        _ => (
                            200,
                            serde_json::json!({
                                "protocol_version": AGENT_PROTOCOL_VERSION,
                                "accepted": 0,
                            })
                            .to_string(),
                        ),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        SessionServer {
            url,
            registers,
            heartbeats,
            socket_requests,
            sockets_opened,
            sockets_closed,
        }
    }

    /// The case of the standing run: the delivery socket stays open and the
    /// heartbeat gets 404. The session ends, the agent closes the socket,
    /// and the next session registers again under the same agent id and
    /// stays up.
    #[tokio::test]
    async fn a_session_lost_by_the_server_ends_and_the_agent_registers_again() {
        let server = session_server(1).await;
        let agent = test_agent(&server.url);
        let mut agent_id = None;

        let first = tokio::time::timeout(
            Duration::from_secs(5),
            connect_and_serve(&agent, &mut agent_id),
        )
        .await
        .expect("the session ends when the server has lost it");
        let err = first.expect_err("a lost session is an error");
        assert_eq!(
            session_lost(&err),
            Some(SessionLost {
                taken_before: false
            }),
            "{err:#}"
        );
        assert_eq!(agent_id.as_deref(), Some("agent-1176"));
        // The server sees the close a moment after the agent sends it; a slow
        // CI runner can take longer than a fixed sleep, so wait for it.
        let closed_by = tokio::time::Instant::now() + Duration::from_secs(5);
        while server.sockets_closed.load(Ordering::SeqCst) == 0
            && tokio::time::Instant::now() < closed_by
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            server.sockets_closed.load(Ordering::SeqCst),
            1,
            "the socket of the lost session is closed (socket requests {}, opened {})",
            server.socket_requests.load(Ordering::SeqCst),
            server.sockets_opened.load(Ordering::SeqCst),
        );

        // The next session: a new register under the same id; its heartbeat
        // is taken, and the session stays up.
        let second = tokio::time::timeout(
            Duration::from_millis(1500),
            connect_and_serve(&agent, &mut agent_id),
        )
        .await;
        assert!(second.is_err(), "the new session stays up: {second:?}");
        let registers = server.registers.lock().unwrap().clone();
        assert_eq!(registers.len(), 2, "the agent registers again");
        assert!(
            registers[1].contains("\"agent_id\":\"agent-1176\""),
            "the same id: {}",
            registers[1]
        );
        assert!(server.heartbeats.load(Ordering::SeqCst) >= 2);
    }
}
