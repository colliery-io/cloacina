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

//! Execution-agent fleet HTTP endpoints (CLOACI-I-0114 / T-0631).
//!
//! - `POST /v1/agent/register`  — agents register their target triple + capacity.
//! - `POST /v1/agent/heartbeat` — periodic liveness + capacity update.
//! - `POST /v1/agent/result`    — agent reports outcome of a work packet.
//! - `GET  /v1/agent/artifact/{digest}` — content-addressed artifact fetch.
//!
//! The substrate handles server→agent work-packet push (recipient =
//! `agent:<agent_id>`). Result reconciliation through the shared
//! [`cloacina::executor::TaskResultHandler`] (T-0630) lands in T-0633 — for
//! T-0631 the result endpoint accepts + logs.

use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use cloacina::fleet::{
    AGENT_PROTOCOL_VERSION, AgentHeartbeatRequest, AgentHeartbeatResponse,
    AgentKeyReplenishRequest, AgentKeyReplenishResponse, AgentOutcome, AgentRegisterRequest,
    AgentRegisterResponse, AgentResultRequest, AgentResultResponse, AgentUndecodableRequest,
    AgentUndecodableResponse, EphemeralKeyEntry, MIN_AGENT_PROTOCOL_VERSION,
};
use cloacina::security::ownership::{AgentOwner, Principal, Refusal};
use tracing::{debug, info, warn};
use uuid::Uuid;

use cloacina::dal::unified::FleetAgentRegistration;

use crate::AppState;
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::json_body::ApiJson;

/// CLOACI-T-0861 / D-5 — target size of an agent's server-side one-time key pool.
/// The heartbeat response asks the agent to top up toward this whenever
/// consumption has drawn the pool below it. Matches the agent's own target.
pub(crate) const AGENT_KEY_POOL_TARGET: usize = 32;

/// CLOACINA-T-1172 — the most one-time keys the server holds for one agent. A
/// top-up past it is cut to it, so an agent cannot grow the shared table
/// without end. Twice the target leaves room for an agent of the previous
/// minor during a roll, which tops up by its own count.
pub(crate) const AGENT_KEY_POOL_MAX: usize = 2 * AGENT_KEY_POOL_TARGET;

// `server_host_target_triple` moved to `cloacina::fleet::host_target_triple`
// in T-0632 so server + agent compute it from the same code (the OQ-6
// fail-closed comparison is exact-string and depends on this).

/// The agent protocol numbers this server accepts: a range, so that an agent
/// of the previous minor keeps working when the number moves (CLOACINA-T-1086).
fn require_protocol_version(version: u32) -> Result<(), ApiError> {
    if (MIN_AGENT_PROTOCOL_VERSION..=AGENT_PROTOCOL_VERSION).contains(&version) {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "protocol_version_mismatch",
            format!(
                "agent protocol_version {} not supported (server speaks {} to {})",
                version, MIN_AGENT_PROTOCOL_VERSION, AGENT_PROTOCOL_VERSION
            ),
        ))
    }
}

/// The agent's release (CLOACINA-T-1086): the server accepts its own minor
/// and the one before. Others get 400 `agent_version_unsupported` with both
/// releases; nothing is written to the roster.
fn require_agent_release(agent_version: Option<&str>) -> Result<(), ApiError> {
    use cloacina_api_types::version::{AGENT_VERSION_UNSUPPORTED, RELEASE, check_agent_release};
    check_agent_release(RELEASE, agent_version)
        .map_err(|message| ApiError::bad_request(AGENT_VERSION_UNSUPPORTED, message))
}

/// The caller key as the ownership rules see it
/// ([`cloacina::security::ownership`]).
pub(crate) fn principal_of(auth: &AuthenticatedKey) -> Principal {
    Principal {
        key_id: auth.key_id,
        tenant_id: auth.tenant_id.clone(),
        is_admin: auth.is_admin,
    }
}

/// Refuse an agent-protocol call unless the caller key holds the agent
/// (CLOACINA-T-1050, CLOACINA-T-1051; the rule is
/// [`Principal::may_act_as_agent`]). Returns the roster row's owner.
///
/// - No row has the id: 404 `agent_not_registered`. The agent registers
///   again.
/// - The row is in another tenant, or another key holds it: 403
///   `agent_access_denied`, one answer for both.
///
/// A platform admin key gets no bypass. The row is read from the DB-backed
/// roster (CLOACI-T-0916), so the answer is the same on every replica.
async fn require_agent_owner(
    state: &AppState,
    auth: &AuthenticatedKey,
    agent_id: &str,
) -> Result<AgentOwner, ApiError> {
    let row = state
        .agent_registry
        .agent_owner(agent_id)
        .await
        .map_err(|e| ApiError::internal_logged("agent roster lookup failed", &e))?;
    match (principal_of(auth).may_act_as_agent(row.as_ref()), row) {
        (Ok(()), Some(row)) => Ok(row),
        (Err(Refusal::UnknownAgent), _) | (Ok(()), None) => Err(ApiError::not_found(
            "agent_not_registered",
            format!("agent not registered: {} (re-register)", agent_id),
        )),
        (Err(why), _) => {
            warn!(
                agent_id = %agent_id,
                api_key = %auth.name,
                tenant = ?auth.tenant_id,
                reason = %why,
                "agent call refused: the key does not hold this agent"
            );
            Err(ApiError::forbidden(
                "agent_access_denied",
                "this key does not hold the agent",
            ))
        }
    }
}

/// `POST /v1/agent/register`
#[utoipa::path(
    post,
    path = "/v1/agent/register",
    summary = "Register an agent",
    description = "An agent registers at start with its platform, its capacity and a pool of one-time keys. The server accepts an agent of its own minor release and of the one before.",
    tag = "agents",
    request_body(content = Object, description = "An `AgentRegisterRequest` of the agent protocol: `protocol_version`, `agent_id` (optional; the server makes one when it is absent), `max_concurrency`, `target_triple`, `capabilities`, `ephemeral_key_pool`, `cpu_millis`, `memory_bytes`, `agent_version`, `plugin_interface_version`"),
    responses(
        (status = 200, description = "Registered. An `AgentRegisterResponse`: `protocol_version`, `agent_id`, `heartbeat_interval_seconds`, `key_expires_at`", body = Object),
        (status = 400, description = "The protocol version or the agent release is not supported. Codes: `protocol_version_mismatch`, `agent_version_unsupported`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or has no tenant. Codes: `insufficient_permissions`, `agent_no_tenant`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "Another tenant or another key holds this agent ID. Codes: `agent_id_taken`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn register_agent(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    ApiJson(req): ApiJson<AgentRegisterRequest>,
) -> Result<Json<AgentRegisterResponse>, ApiError> {
    require_protocol_version(req.protocol_version)?;
    if let Err(refused) = require_agent_release(req.agent_version.as_deref()) {
        warn!(
            api_key = %auth.name,
            tenant = ?auth.tenant_id,
            agent_id = ?req.agent_id,
            agent_version = ?req.agent_version,
            "agent register refused: its release is not accepted"
        );
        return Err(refused);
    }

    let agent_id = req
        .agent_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    // CLOACI-T-0861 / D-5 — seed the server-side one-time key pool from the
    // agent's advertised entries. A pre-pool agent that sent only the single
    // `ephemeral_public_key` is accommodated by synthesizing one pool entry so
    // one secret-bearing dispatch can still be served; a modern agent sends a
    // full pool. A register by the key that holds the id overwrites the
    // record (and its pool) wholesale. CLOACINA-T-1172: the pool is the
    // shared table, held to AGENT_KEY_POOL_MAX keys.
    let mut pool_entries = req.ephemeral_key_pool.clone();
    pool_entries.truncate(AGENT_KEY_POOL_MAX);
    if pool_entries.is_empty()
        && let Some(pk) = req.ephemeral_public_key.clone()
    {
        pool_entries.push(EphemeralKeyEntry {
            key_id: format!("legacy-{}", agent_id),
            public_key_b64: pk,
        });
    }
    let pool_size = pool_entries.len();

    // CLOACI-T-0916: the roster row is DB-backed (visible to every replica);
    // so is the one-time key pool (CLOACINA-T-1172).
    //
    // CLOACINA-T-1051: the row gets the tenant of the key and the key as its
    // owner. An id the server assigned is new. An id the caller chose is
    // checked in the same transaction as the write: a register for an id
    // that another tenant or another key holds is refused, and the holder's
    // row and key pool stay as they are.
    let registered = state
        .agent_registry
        .register(
            FleetAgentRegistration {
                agent_id: agent_id.clone(),
                target_triple: req.target_triple.clone(),
                capabilities: req.capabilities.clone(),
                max_concurrency: req.max_concurrency,
                // CLOACINA-T-1027: the agent's totals, when it reports them.
                cpu_millis: req.cpu_millis,
                memory_bytes: req.memory_bytes,
                // CLOACINA-T-1086: what dispatch matches on.
                agent_version: req.agent_version.clone(),
                protocol_version: Some(req.protocol_version),
                plugin_interface_version: req.plugin_interface_version,
            },
            pool_entries,
            &principal_of(&auth),
        )
        .await
        .map_err(|e| ApiError::internal_logged("agent registration persist failed", &e))?;
    // CLOACINA-T-1118: a key with no tenant registers no agent, whatever its
    // role. No route makes an `agent` key with no tenant; this is the check
    // for a key row written some other way.
    if let Err(Refusal::NoTenant) = registered {
        warn!(
            agent_id = %agent_id,
            api_key = %auth.name,
            "agent register refused: the key has no tenant"
        );
        return Err(ApiError::forbidden(
            "agent_no_tenant",
            "an agent registers with a key of a tenant; this key has no tenant",
        ));
    }
    if let Err(why) = registered {
        warn!(
            agent_id = %agent_id,
            api_key = %auth.name,
            tenant = ?auth.tenant_id,
            reason = %why,
            "agent register refused: another key holds this agent id"
        );
        return Err(ApiError::conflict(
            "agent_id_taken",
            format!(
                "agent id {agent_id} is held by another key; register with the key that holds \
                 it, or with no agent_id to get a new one"
            ),
        ));
    }

    info!(
        agent_id = %agent_id,
        api_key = %auth.name,
        tenant = ?auth.tenant_id,
        target_triple = %req.target_triple,
        max_concurrency = req.max_concurrency,
        key_pool = pool_size,
        agent_version = ?req.agent_version,
        plugin_interface_version = ?req.plugin_interface_version,
        "agent registered"
    );

    // CLOACINA-T-1083: the agent learns when its key expires. A failed
    // lookup leaves it out: the register itself has succeeded.
    let key_expires_at = cloacina::dal::DAL::new(state.database.clone())
        .api_keys()
        .get_key(auth.key_id)
        .await
        .ok()
        .flatten()
        .and_then(|k| k.expires_at)
        .map(|t| t.to_rfc3339());

    Ok(Json(AgentRegisterResponse {
        protocol_version: AGENT_PROTOCOL_VERSION,
        agent_id,
        // Operator-configured (CLOACI-T-0639); defaults to
        // DEFAULT_HEARTBEAT_INTERVAL_SECONDS. The agent heartbeats at this rate
        // and the server's liveness sweeper uses the same basis.
        heartbeat_interval_seconds: state.agent_heartbeat_interval_seconds,
        key_expires_at,
    }))
}

/// Add an agent's worker counts to the server's metrics (CLOACINA-T-1126). A
/// retire reason outside the known list is counted as `other`, so an agent
/// cannot make new label values.
fn record_worker_counts(counts: &cloacina::fleet::AgentWorkerCounts) {
    if counts.cold_starts > 0 {
        metrics::counter!("cloacina_fleet_worker_starts_total", "start" => "cold")
            .increment(counts.cold_starts);
    }
    if counts.warm_starts > 0 {
        metrics::counter!("cloacina_fleet_worker_starts_total", "start" => "warm")
            .increment(counts.warm_starts);
    }
    for (reason, n) in &counts.retired {
        if *n == 0 {
            continue;
        }
        metrics::counter!(
            "cloacina_fleet_warm_workers_retired_total",
            "reason" => retire_reason_label(reason)
        )
        .increment(*n);
    }
}

/// The metric label of a warm-worker retire reason: a known reason, else
/// `other`.
fn retire_reason_label(reason: &str) -> &'static str {
    cloacina::fleet::WARM_RETIRE_REASONS
        .iter()
        .copied()
        .find(|known| *known == reason)
        .unwrap_or("other")
}

/// `POST /v1/agent/heartbeat`
#[utoipa::path(
    post,
    path = "/v1/agent/heartbeat",
    summary = "Agent heartbeat",
    description = "Sent every few seconds: the capacity of the agent and the pushes it works on. The answer can ask for more one-time keys.",
    tag = "agents",
    request_body(content = Object, description = "An `AgentHeartbeatRequest`: `protocol_version`, `agent_id`, `in_flight`, `available_capacity`, `in_flight_push_ids`, `worker_counts`"),
    responses(
        (status = 200, description = "Taken. An `AgentHeartbeatResponse`: `protocol_version`, and `replenish_keys`, the number of one-time keys the server asks the agent to add", body = Object),
        (status = 400, description = "The protocol version is not one the server supports. Codes: `protocol_version_mismatch`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or another key holds the agent. Codes: `insufficient_permissions`, `agent_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The agent is not registered; register again. Codes: `agent_not_registered`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn heartbeat_agent(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    ApiJson(req): ApiJson<AgentHeartbeatRequest>,
) -> Result<Json<AgentHeartbeatResponse>, ApiError> {
    require_protocol_version(req.protocol_version)?;
    require_agent_owner(&state, &auth, &req.agent_id).await?;

    // CLOACI-T-0916: heartbeat lands in the DB-backed roster, so it succeeds
    // no matter which replica handled the registration (no more "not
    // registered" flapping behind a non-affine load balancer).
    let known = state
        .agent_registry
        .record_heartbeat(&req.agent_id, req.in_flight, req.available_capacity)
        .await
        .map_err(|e| ApiError::internal_logged("agent heartbeat persist failed", &e))?;
    if !known {
        return Err(ApiError::not_found(
            "agent_not_registered",
            format!("agent not registered: {} (re-register)", req.agent_id),
        ));
    }
    // CLOACINA-T-1126 — the agent's worker starts and warm-worker retirements
    // since its last heartbeat.
    if let Some(counts) = &req.worker_counts {
        record_worker_counts(counts);
    }
    // CLOACINA-T-1011 — renew the lease of the work packets the agent says it
    // still works on, so the delivery sweeper does not push them again. Best
    // effort: on a failure the sweeper pushes again and the agent ignores the
    // re-push of a packet it has in work. The renewal names the rows by id;
    // `renew_delivered` touches only the rows addressed to this agent, and
    // the caller holds this agent (checked above), so one agent cannot renew
    // the rows of another (CLOACINA-T-1052).
    if !req.in_flight_push_ids.is_empty() {
        let recipient = format!(
            "{}{}",
            cloacina::fleet::AGENT_RECIPIENT_PREFIX,
            req.agent_id
        );
        let dal = cloacina::dal::DAL::new(state.database.clone());
        if let Err(e) = dal
            .delivery_outbox()
            .renew_delivered(&recipient, &req.in_flight_push_ids)
            .await
        {
            tracing::warn!(agent_id = %req.agent_id, error = %e, "work packet lease renewal failed");
        }
    }
    // CLOACI-T-0861 / D-5 — tell the agent how many one-time keys to top up if
    // secret-bearing dispatches have drawn the pool below its target. The pool
    // is the shared table (CLOACINA-T-1172), so every replica answers the same.
    // A failed read asks for none: the heartbeat itself has succeeded, and the
    // next one asks again.
    let replenish_keys = match state
        .agent_registry
        .key_pool_deficit(&req.agent_id, AGENT_KEY_POOL_TARGET)
        .await
    {
        Ok(deficit) => deficit as u32,
        Err(e) => {
            warn!(agent_id = %req.agent_id, error = %e, "key pool count failed");
            0
        }
    };
    Ok(Json(AgentHeartbeatResponse {
        protocol_version: AGENT_PROTOCOL_VERSION,
        replenish_keys,
    }))
}

/// `POST /v1/agent/keys` — CLOACI-T-0861 / D-5 one-time key-pool top-up.
///
/// The agent appends fresh [`EphemeralKeyEntry`]s to its server-side pool, either
/// in response to the heartbeat replenish signal or proactively. De-duped by
/// `key_id`. An unknown agent is rejected (it should re-register), and so is
/// a key that does not hold the agent: the keys are what the server wraps
/// the agent's secrets to.
#[utoipa::path(
    post,
    path = "/v1/agent/keys",
    summary = "Add one-time keys",
    description = "Adds X25519 public keys to the pool of the agent. The server wraps the secrets of a task to one of them.",
    tag = "agents",
    request_body(content = Object, description = "An `AgentKeyReplenishRequest`: `protocol_version`, `agent_id`, and `keys`, a list of `{key_id, public_key_b64}` X25519 public keys"),
    responses(
        (status = 200, description = "Taken. An `AgentKeyReplenishResponse`: `protocol_version` and `accepted`, the number of keys added", body = Object),
        (status = 400, description = "The protocol version is not one the server supports. Codes: `protocol_version_mismatch`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or another key holds the agent. Codes: `insufficient_permissions`, `agent_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The agent is not registered; register again. Codes: `agent_not_registered`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn replenish_keys(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    ApiJson(req): ApiJson<AgentKeyReplenishRequest>,
) -> Result<Json<AgentKeyReplenishResponse>, ApiError> {
    require_protocol_version(req.protocol_version)?;
    // CLOACI-T-0916: registration is checked against the DB-backed roster (any
    // replica); the keys land in the shared pool (CLOACINA-T-1172), cut to
    // what the pool has room for below AGENT_KEY_POOL_MAX.
    require_agent_owner(&state, &auth, &req.agent_id).await?;
    let room = state
        .agent_registry
        .key_pool_deficit(&req.agent_id, AGENT_KEY_POOL_MAX)
        .await
        .map_err(|e| ApiError::internal_logged("agent key pool count failed", &e))?;
    let mut keys = req.keys;
    keys.truncate(room);
    let accepted = state
        .agent_registry
        .replenish_secret_keys(&req.agent_id, keys)
        .await
        .map_err(|e| ApiError::internal_logged("agent key pool top-up failed", &e))?;
    debug!(agent_id = %req.agent_id, accepted, "agent key pool topped up");
    Ok(Json(AgentKeyReplenishResponse {
        protocol_version: AGENT_PROTOCOL_VERSION,
        accepted: accepted as u32,
    }))
}

/// `POST /v1/agent/result`
///
/// Routes the agent's outcome to the `FleetCoordinator` so the
/// `FleetExecutor::execute` call that's awaiting this `task_execution_id`
/// can wake up and reconcile through `TaskResultHandler::handle_outcome`.
/// If no executor waits on this replica, the report is stored in the fleet
/// result inbox and the replica that dispatched the task takes it
/// (CLOACINA-T-1015). A report nobody waits for (a stale duplicate after a
/// retry, or a report whose replica stopped) changes no state. A report that
/// can be neither forwarded nor stored is answered with a 5xx, so the agent
/// sends it again.
///
/// CLOACINA-T-1050: the caller key must hold the agent the report names (an
/// unknown agent id is a 404, another key's agent a 403). The wait then takes
/// the report only if it comes from the tenant and the agent its packet went
/// to, with the dispatch id of the packet
/// ([`cloacina::security::ownership::DispatchTarget::check_report`]).
#[utoipa::path(
    post,
    path = "/v1/agent/result",
    summary = "Report a task result",
    description = "The outcome of one work packet. A report nobody waits for (a stale duplicate) changes nothing. A 5xx answer means the report was not stored: send it again.",
    tag = "agents",
    request_body(content = Object, description = "An `AgentResultRequest`: `protocol_version`, `agent_id`, `task_execution_id`, `attempt`, `dispatch_id`, `duration_ms`, `outcome` (tagged by `kind`), `output`"),
    responses(
        (status = 200, description = "Taken. An `AgentResultResponse`: `protocol_version`", body = Object),
        (status = 400, description = "The protocol version is not supported, or `task_execution_id` is not a UUID. Codes: `invalid_task_execution_id`, `protocol_version_mismatch`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or another key holds the agent. Codes: `insufficient_permissions`, `agent_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The agent is not registered; register again. Codes: `agent_not_registered`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn report_result(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    ApiJson(mut req): ApiJson<AgentResultRequest>,
) -> Result<Json<AgentResultResponse>, ApiError> {
    require_protocol_version(req.protocol_version)?;
    // CLOACINA-T-1091: the output is held to the server's cap here, before
    // the report can be stored in the result inbox.
    req.output = crate::task_output::cap(req.output.take(), crate::task_output::max_bytes());
    let agent_row = require_agent_owner(&state, &auth, &req.agent_id).await?;

    // CLOACI-T-0780: a refusal is an EXPECTED fail-closed outcome — and now rare,
    // since the fleet only dispatches to agents with a runnable arch. Log it at
    // debug so the backstop stays quiet; real results (success/failure) stay at info.
    log_reported_result(&req);

    // The task_execution_id arrives from the wire as a string; the
    // coordinator's key is a `UniversalUuid` to match what the FleetExecutor
    // registered with. Parse defensively.
    let task_id = match uuid::Uuid::parse_str(&req.task_execution_id) {
        Ok(u) => cloacina::database::universal_types::UniversalUuid(u),
        Err(e) => {
            return Err(ApiError::bad_request(
                "invalid_task_execution_id",
                format!(
                    "task_execution_id is not a valid UUID: {} ({})",
                    req.task_execution_id, e
                ),
            ));
        }
    };

    // CLOACINA-T-1015: a wait on this replica gets the report at once. With
    // no wait here the report is stored for the replica that dispatched the
    // task: the agent posts to the Service, so any replica can get it. The
    // rules of CLOACINA-A-0017 are the same on both paths: a report resolves
    // only its own dispatch, and one that no replica waits for changes no
    // state (it is deleted by age and counted in
    // `cloacina_fleet_orphan_results_total`).
    let agent_id = req.agent_id.clone();
    let attempt = req.attempt;
    let dispatch_id = req.dispatch_id.clone();
    let duration_ms = req.duration_ms;
    let inbox = cloacina::dal::DAL::new(state.database.clone());
    // The report goes on with the tenant of the agent row the key was checked
    // against. A stored report keeps it, so the replica that takes it runs
    // the same check.
    let checked = crate::fleet_coordinator::CheckedReport::new(&agent_row, req);
    match state
        .fleet_coordinator
        .accept(&inbox, task_id, checked)
        .await
    {
        Ok(crate::fleet_coordinator::Accepted::Local) => {}
        // A wait here is for this dispatch and the sender is not the agent
        // it went to. The coordinator logged and counted it; no state
        // changed. The answer is the one an orphan gets.
        Ok(crate::fleet_coordinator::Accepted::Refused(_)) => {}
        Ok(crate::fleet_coordinator::Accepted::Stored) => {
            tracing::info!(
                task_id = %task_id,
                agent_id = %agent_id,
                attempt,
                dispatch_id = ?dispatch_id,
                duration_ms,
                "agent result is for no dispatch this replica waits for: stored for the replica \
                 that does"
            );
        }
        Err(e) => {
            // Neither forwarded nor stored. A 5xx makes the agent send the
            // report again (it retries with backoff).
            return Err(ApiError::internal_logged("agent result not accepted", &e));
        }
    }

    Ok(Json(AgentResultResponse {
        protocol_version: AGENT_PROTOCOL_VERSION,
    }))
}

/// `POST /v1/agent/undecodable` (CLOACINA-T-1058)
///
/// An agent got a push that it cannot decode. It has no task id, so it names
/// the push by its delivery-outbox id. The server reads its own row, and the
/// dispatch of that packet ends with a failure that names a likely version
/// mismatch: the task's retry policy decides the next run, a graph firing
/// ends with the error
/// ([`crate::fleet_coordinator::fail_undecodable_packet`]).
///
/// The caller key must hold the agent (as for a result), and the row must be
/// addressed to that agent in its tenant (as for an ack). A row of another
/// recipient or tenant and an unknown row id get the same 404
/// `delivery_row_not_found`, and nothing changes. A 5xx makes the agent send
/// the message again.
#[utoipa::path(
    post,
    path = "/v1/agent/undecodable",
    summary = "Report an undecodable push",
    description = "The agent could not decode a push, so it names the push by its delivery row. The dispatch ends with a failure that names a likely version mismatch.",
    tag = "agents",
    request_body(content = Object, description = "An `AgentUndecodableRequest`: `protocol_version`, `agent_id`, `push_id` (the delivery row of the push), `error`, `agent_version`"),
    responses(
        (status = 200, description = "Taken: the dispatch of the packet ends with a failure. An `AgentUndecodableResponse`: `protocol_version`", body = Object),
        (status = 400, description = "The protocol version is not supported, or the delivery row holds no work packet. Codes: `not_a_work_packet`, `protocol_version_mismatch`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or another key holds the agent. Codes: `insufficient_permissions`, `agent_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The agent is not registered, or no delivery row with this ID is addressed to this agent. Codes: `agent_not_registered`, `delivery_row_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn report_undecodable(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    ApiJson(req): ApiJson<AgentUndecodableRequest>,
) -> Result<Json<AgentUndecodableResponse>, ApiError> {
    use crate::fleet_coordinator::Undecodable;

    require_protocol_version(req.protocol_version)?;
    let agent_row = require_agent_owner(&state, &auth, &req.agent_id).await?;
    let db = cloacina::dal::DAL::new(state.database.clone());
    match crate::fleet_coordinator::fail_undecodable_packet(
        &state.fleet_coordinator,
        &db,
        &agent_row,
        &req,
    )
    .await
    {
        Ok(Undecodable::Failed(_)) | Ok(Undecodable::AlreadyAcked) => {}
        Ok(Undecodable::NoRow) | Ok(Undecodable::NotOwned) => {
            return Err(ApiError::not_found(
                "delivery_row_not_found",
                format!("no delivery row {} of this agent", req.push_id),
            ));
        }
        Ok(Undecodable::NotAPacket) => {
            return Err(ApiError::bad_request(
                "not_a_work_packet",
                format!("delivery row {} holds no work packet", req.push_id),
            ));
        }
        Err(e) => {
            return Err(ApiError::internal_logged(
                "undecodable-packet message not accepted",
                &e,
            ));
        }
    }
    Ok(Json(AgentUndecodableResponse {
        protocol_version: AGENT_PROTOCOL_VERSION,
    }))
}

/// The database that holds the packages the caller may fetch
/// (CLOACI-T-0781, CLOACINA-T-1016). A tenant's packages live in ITS schema,
/// so the three content-addressed fetch routes below must all read there:
///
/// - a tenant key reads its own tenant's database (`resolve("public")` is the
///   admin schema, so a key of the `public` tenant reads public);
/// - a platform admin key (no tenant) reads the admin schema;
/// - a key with no tenant that is not a platform admin reads nothing.
///
/// A tenant database that does not resolve is an error. It is never replaced
/// by the admin schema: that would hand a tenant key the public packages.
async fn caller_package_db(
    state: &AppState,
    auth: &AuthenticatedKey,
) -> Result<cloacina::database::Database, ApiError> {
    match &auth.tenant_id {
        Some(tenant) => state
            .tenant_databases
            .resolve(tenant, &state.database)
            .await
            .map_err(|e| ApiError::internal_logged("tenant database error", &e)),
        None if auth.is_admin => Ok(state.database.clone()),
        None => Err(ApiError::forbidden(
            "tenant_access_denied",
            "key has no tenant",
        )),
    }
}

/// `GET /v1/agent/artifact/{digest}` — content-addressed cdylib fetch.
///
/// Returns the raw cdylib bytes for the `workflow_packages` row whose
/// `content_hash == digest` and `build_status == 'success'`, read from the
/// caller's tenant (see [`caller_package_db`]). A digest of another tenant is
/// a 404, the same as an unknown digest.
#[utoipa::path(
    get,
    path = "/v1/agent/artifact/{digest}",
    summary = "Fetch a compiled package",
    description = "The compiled library of the built package with this content hash, from the caller's tenant. A digest of another tenant is not found.",
    tag = "agents",
    params(
        ("digest" = String, Path, description = "Content hash of the built package"),
    ),
    responses(
        (status = 200, description = "The compiled library of the package", body = [u8], content_type = "application/octet-stream"),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or has no tenant and is not a platform admin key. Codes: `insufficient_permissions`, `tenant_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No built package of the caller's tenant has this digest. Codes: `artifact_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn fetch_artifact(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(digest): Path<String>,
) -> Result<Response, ApiError> {
    let dal = cloacina::dal::DAL::new(caller_package_db(&state, &auth).await?);
    let build = dal
        .workflow_packages()
        .get_build_by_content_hash(&digest)
        .await
        .map_err(|e| ApiError::internal_logged("artifact lookup failed", &e))?;

    let Some(build) = build else {
        return Err(ApiError::not_found(
            "artifact_not_found",
            format!("no successfully-compiled artifact with digest {}", digest),
        ));
    };

    // Long-cacheable: content-addressed, so the bytes for a given digest
    // never change. Agents typically cache locally by digest as well.
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable");
    // CLOACINA-T-1254: the target of the build served, not the server's.
    // No library, no header.
    if let Some(target) = build.target_triple {
        builder = builder.header("x-build-target-triple", target);
    }
    let resp = builder
        .body(Body::from(build.data))
        .map_err(|e| ApiError::internal_logged("build artifact response", &e))?;
    Ok(resp)
}

/// `GET /v1/agent/source/{digest}` — content-addressed package SOURCE fetch
/// (CLOACI-T-0716). Returns the uploaded `.cloacina` archive for the package
/// whose active build has `content_hash == digest`. Used for Python packages:
/// they have no cdylib (`/artifact/{digest}` is empty), so the agent fetches
/// the archive and imports the `workflow/` + `vendor/` tree via PyO3. Reads
/// the caller's tenant, as `fetch_artifact` does.
#[utoipa::path(
    get,
    path = "/v1/agent/source/{digest}",
    summary = "Fetch a package source",
    description = "The uploaded `.cloacina` archive of the package with this content hash. A Python package has no compiled library, so the agent runs its source.",
    tag = "agents",
    params(
        ("digest" = String, Path, description = "Content hash of the built package"),
    ),
    responses(
        (status = 200, description = "The uploaded `.cloacina` archive of the package", body = [u8], content_type = "application/octet-stream"),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or has no tenant and is not a platform admin key. Codes: `insufficient_permissions`, `tenant_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No package of the caller's tenant has this digest. Codes: `source_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn fetch_source(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(digest): Path<String>,
) -> Result<Response, ApiError> {
    let dal = cloacina::dal::DAL::new(caller_package_db(&state, &auth).await?);
    let bytes = dal
        .workflow_packages()
        .get_package_archive_by_content_hash(&digest)
        .await
        .map_err(|e| ApiError::internal_logged("source lookup failed", &e))?;

    let Some(bytes) = bytes else {
        return Err(ApiError::not_found(
            "source_not_found",
            format!("no package source archive with digest {}", digest),
        ));
    };

    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(bytes))
        .map_err(|e| ApiError::internal_logged("build source response", &e))?;
    Ok(resp)
}

/// `GET /v1/agent/python-vendor/{digest}?platform=<arch>-<os>` — the
/// dependencies the compiler vendored for the Python package whose active
/// build has `content_hash == digest`, for the agent's platform
/// (CLOACINA-T-1073). The body is the archive the agent's loader unpacks into
/// `vendor/<platform>/`.
///
/// 204: the package has no vendored set for this platform (it ships its own
/// `vendor/` folder, has no dependencies, or the compiler did not vendor for
/// this platform). 404: no such package for the caller's tenant. Reads the
/// caller's tenant, as `fetch_artifact` does.
#[utoipa::path(
    get,
    path = "/v1/agent/python-vendor/{digest}",
    summary = "Fetch vendored Python dependencies",
    description = "The dependencies the compiler vendored for the package, for the platform of the agent.",
    tag = "agents",
    params(
        ("digest" = String, Path, description = "Content hash of the built package"),
        ("platform" = String, Query, description = "The platform of the agent, `<arch>-<os>`"),
    ),
    responses(
        (status = 200, description = "The archive of the vendored Python dependencies for the platform", body = [u8], content_type = "application/octet-stream"),
        (status = 204, description = "The package has no vendored set for this platform"),
        (status = 400, description = "No `platform` query parameter. Codes: `platform_required`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or has no tenant and is not a platform admin key. Codes: `insufficient_permissions`, `tenant_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No built package of the caller's tenant has this digest. Codes: `package_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn fetch_python_vendor(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(digest): Path<String>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let Some(platform) = params.get("platform").filter(|p| !p.is_empty()) else {
        return Err(ApiError::bad_request(
            "platform_required",
            "give the agent's platform: ?platform=<arch>-<os>",
        ));
    };

    let dal = cloacina::dal::DAL::new(caller_package_db(&state, &auth).await?);
    let Some((package_name, version)) = dal
        .workflow_packages()
        .get_package_name_version_by_content_hash(&digest)
        .await
        .map_err(|e| ApiError::internal_logged("python vendor lookup failed", &e))?
    else {
        return Err(ApiError::not_found(
            "package_not_found",
            format!("no successfully-built package with digest {}", digest),
        ));
    };

    let bytes = dal
        .workflow_packages()
        .get_python_vendor_artifact(&package_name, &version, platform)
        .await
        .map_err(|e| ApiError::internal_logged("python vendor lookup failed", &e))?;

    let resp = match bytes {
        Some(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(bytes)),
        None => Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty()),
    }
    .map_err(|e| ApiError::internal_logged("build python vendor response", &e))?;
    Ok(resp)
}

/// One bundled constructor provider in a [`AgentProvidersResponse`].
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct AgentProviderEntry {
    /// The name of the provider.
    pub name: String,
    /// The packed provider archive, base64-encoded.
    pub data: String,
}

/// The constructor providers of a package, for an agent.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct AgentProvidersResponse {
    pub providers: Vec<AgentProviderEntry>,
}

/// `GET /v1/agent/providers/{digest}` — the bundled CONSTRUCTOR PROVIDERS for
/// the package whose active build has `content_hash == digest`
/// (CLOACI-T-0838). Agents fetch these alongside the artifact so their load
/// path can resolve `constructor!` nodes exactly like the server's reconciler
/// Step 5b: unpack the bundles, set the provider search path, load each node.
/// Empty list = the package uses no constructors. Reads the caller's tenant,
/// as `fetch_artifact` does.
#[utoipa::path(
    get,
    path = "/v1/agent/providers/{digest}",
    summary = "Fetch constructor providers",
    description = "The constructor providers bundled with the package, so the agent can load its `constructor!` nodes.",
    tag = "agents",
    params(
        ("digest" = String, Path, description = "Content hash of the built package"),
        ("target_triple" = Option<String>, Query, description = "The platform of the agent, `<arch>-<os>`. Absent: the primary rows"),
    ),
    responses(
        (status = 200, description = "The constructor providers bundled with the package; an empty list when it uses none", body = AgentProvidersResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or has no tenant and is not a platform admin key. Codes: `insufficient_permissions`, `tenant_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No built package of the caller's tenant has this digest. Codes: `package_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn fetch_providers(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(digest): Path<String>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<AgentProvidersResponse>, ApiError> {
    use base64::Engine as _;

    let dal = cloacina::dal::DAL::new(caller_package_db(&state, &auth).await?);
    let Some((package_name, version)) = dal
        .workflow_packages()
        .get_package_name_version_by_content_hash(&digest)
        .await
        .map_err(|e| ApiError::internal_logged("provider lookup failed", &e))?
    else {
        return Err(ApiError::not_found(
            "package_not_found",
            format!("no successfully-built package with digest {}", digest),
        ));
    };

    let rows = dal
        .workflow_packages()
        .get_providers_for_package(&package_name, &version, None)
        .await
        .map_err(|e| ApiError::internal_logged("provider fetch failed", &e))?;

    // CLOACI-T-0908: select rows for the requesting agent's arch. Agents send
    // `?target_triple=<{arch}-{os}>`; an absent param (a pre-T-0908 agent) gets
    // the primary rows — byte-for-byte the pre-triple behavior.
    let selected = match params.get("target_triple") {
        Some(triple) => {
            cloacina::dal::unified::workflow_packages::select_provider_rows_for_target(rows, triple)
        }
        None => rows
            .into_iter()
            .filter(|r| r.target_triple.is_none())
            .collect(),
    };

    Ok(Json(AgentProvidersResponse {
        providers: selected
            .into_iter()
            .map(|r| AgentProviderEntry {
                name: r.provider_name,
                data: base64::engine::general_purpose::STANDARD
                    .encode(r.provider_data.into_inner()),
            })
            .collect(),
    }))
}

/// `GET /v1/agents` — operator-facing snapshot of the execution-agent fleet
/// roster (admin only). CLOACI-I-0124 / WS-0b. CLOACI-T-0916: read from the
/// DB-backed roster (heartbeat-recency-filtered), so the listing reflects the
/// WHOLE fleet regardless of which replica each agent registered against.
#[utoipa::path(
    get,
    path = "/v1/agents",
    summary = "List execution agents",
    description = "The live agents of the fleet, from the shared roster, so every replica answers the same. A platform admin sees every tenant; a tenant admin sees the agents of its tenant.",
    tag = "fleet",
    responses(
        (status = 200, description = "Fleet roster", body = cloacina_api_types::common::ListResponse<cloacina_api_types::AgentInfo>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_agents(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    let live = match state.agent_registry.live_agents().await {
        Ok(live) => live,
        Err(e) => {
            return ApiError::internal_logged("agent roster read failed", &e).into_response();
        }
    };
    let now = chrono::Utc::now();
    let agents: Vec<cloacina_api_types::AgentInfo> = live
        .into_iter()
        // CLOACI-T-0785: tenant-admins see only their own tenant's agents; god sees all.
        .filter(|r| auth.is_admin || r.tenant_id == auth.tenant_id)
        .map(|r| cloacina_api_types::AgentInfo {
            agent_id: r.agent_id,
            target_triple: r.target_triple,
            max_concurrency: r.max_concurrency,
            in_flight: r.in_flight,
            available_capacity: r.available_capacity,
            seconds_since_heartbeat: (now - r.last_heartbeat_at.0).num_seconds().max(0) as u64,
            capabilities: r.capabilities,
            tenant_id: r.tenant_id,
        })
        .collect();
    Json(cloacina_api_types::common::ListResponse::new(agents)).into_response()
}

/// The log lines of a reported result (CLOACINA-T-1072, CLOACINA-T-1096).
///
/// Info (debug for a refusal) names the report: the agent, the task, the
/// attempt, the kind of outcome and the size of its payload. For a failure it
/// also holds the error message, cut to
/// [`cloacina::task_logs::MAX_LOGGED_ERROR_CHARS`] characters: the rule of the
/// dispatcher's "Task failed" line. The context of a success, the full
/// message of a failure and the message of a refusal are task data: they are
/// in the trace line only, which an operator must turn on.
fn log_reported_result(req: &AgentResultRequest) {
    let failure_message = match &req.outcome {
        AgentOutcome::Failure { message, .. } => Some(cloacina::task_logs::error_for_log(message)),
        _ => None,
    };
    let (kind, payload_bytes) = match &req.outcome {
        AgentOutcome::Success { context } => (
            "success".to_string(),
            serde_json::to_string(context).map(|s| s.len()).unwrap_or(0),
        ),
        AgentOutcome::Failure {
            message,
            classification,
        } => (format!("failure({classification:?})"), message.len()),
        AgentOutcome::Refused { reason, message } => {
            (format!("refused({reason:?})"), message.len())
        }
    };
    if matches!(req.outcome, AgentOutcome::Refused { .. }) {
        debug!(
            agent_id = %req.agent_id,
            task_id = %req.task_execution_id,
            attempt = req.attempt,
            outcome = %kind,
            payload_bytes,
            "agent reported result (refused — fail-closed guard)"
        );
    } else {
        info!(
            agent_id = %req.agent_id,
            task_id = %req.task_execution_id,
            attempt = req.attempt,
            duration_ms = req.duration_ms,
            outcome = %kind,
            payload_bytes,
            // Not a field of a success: `None` writes nothing.
            error = failure_message.as_deref(),
            "agent reported result"
        );
    }
    tracing::trace!(
        agent_id = %req.agent_id,
        task_id = %req.task_execution_id,
        attempt = req.attempt,
        outcome = %serde_json::to_string(&req.outcome).unwrap_or_else(|_| "<unserializable>".into()),
        "agent reported result: the full outcome (task data)"
    );
}

/// The tenant of the caller as the reactor assignments name it: `""` is no
/// tenant.
fn assignment_tenant(auth: &AuthenticatedKey) -> String {
    auth.tenant_id.clone().unwrap_or_default()
}

fn reactor_epoch_stale(reactor: &str, epoch: i64) -> ApiError {
    ApiError::conflict(
        cloacina::fleet::REACTOR_EPOCH_STALE,
        format!(
            "the agent is not the owner of reactor '{reactor}' at epoch {epoch}; stop the reactor"
        ),
    )
}

/// `POST /v1/agent/reactor/checkpoint` — the owner's checkpoint of a reactor
/// that runs on the agent (CLOACINA-T-1319, CLOACINA-A-0024).
///
/// The checkpoint is stored only when the calling agent is the owner of the
/// reactor at the epoch it names: the compare and the write are one
/// statement on the reactor's row. A stored checkpoint replaces the one
/// before. The firings of the request are then written for the tenant's
/// subscribed workflows; a call that is sent again writes them again
/// (at least once).
#[utoipa::path(
    post,
    path = "/v1/agent/reactor/checkpoint",
    summary = "Store a reactor checkpoint",
    description = "The agent that runs a reactor sends all the state of the reactor and its accumulators, with the firings since the checkpoint before. The server stores it only when the agent is the owner of the reactor at the epoch of the request.",
    tag = "agents",
    request_body(content = Object, description = "A `ReactorCheckpointRequest`: `protocol_version`, `agent_id`, `reactor_name`, `epoch`, `version`, `state` (base64), `firings`"),
    responses(
        (status = 200, description = "Stored. A `ReactorCheckpointResponse`: `protocol_version`, `stored_version`", body = Object),
        (status = 400, description = "The protocol version is not one the server supports, or `state` is not base64. Codes: `protocol_version_mismatch`, `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or another key holds the agent. Codes: `insufficient_permissions`, `agent_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The agent is not registered; register again. Codes: `agent_not_registered`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The agent is not the owner of the reactor at that epoch: the agent stops the reactor. Codes: `reactor_epoch_stale`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn store_reactor_checkpoint(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    ApiJson(req): ApiJson<cloacina::fleet::ReactorCheckpointRequest>,
) -> Result<Json<cloacina::fleet::ReactorCheckpointResponse>, ApiError> {
    use base64::Engine as _;
    require_protocol_version(req.protocol_version)?;
    require_agent_owner(&state, &auth, &req.agent_id).await?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&req.state)
        .map_err(|e| {
            ApiError::bad_request("invalid_request", format!("`state` is not base64: {e}"))
        })?;
    let tenant = assignment_tenant(&auth);
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let stored = dal
        .reactor_assignments()
        .store_checkpoint(
            &tenant,
            &req.reactor_name,
            &req.agent_id,
            req.epoch,
            req.version as i64,
            bytes,
        )
        .await
        .map_err(|e| ApiError::internal_logged("reactor checkpoint store failed", &e))?;
    if !stored {
        debug!(
            agent_id = %req.agent_id,
            reactor = %req.reactor_name,
            epoch = req.epoch,
            "a checkpoint of an agent that is not the owner at that epoch: refused"
        );
        return Err(reactor_epoch_stale(&req.reactor_name, req.epoch));
    }
    // The firings, for the tenant's subscribed workflows, in the tenant's
    // schema. The tenant is the caller's, not the one a record names.
    if !req.firings.is_empty() {
        let tenant_dal = cloacina::dal::DAL::new(caller_package_db(&state, &auth).await?);
        for firing in &req.firings {
            let fired_at = chrono::DateTime::from_timestamp_millis(firing.fired_at_unix_ms)
                .map(cloacina::database::universal_types::UniversalTimestamp)
                .unwrap_or_else(cloacina::database::universal_types::UniversalTimestamp::now);
            tenant_dal
                .reactor_subscriptions()
                .insert_firing(&firing.reactor, &tenant, firing.payload.clone(), fired_at)
                .await
                .map_err(|e| ApiError::internal_logged("reactor firing write failed", &e))?;
        }
    }
    Ok(Json(cloacina::fleet::ReactorCheckpointResponse {
        protocol_version: AGENT_PROTOCOL_VERSION,
        stored_version: req.version,
    }))
}

/// The query of `GET /v1/agent/reactor/checkpoint`.
#[derive(Debug, serde::Deserialize)]
pub struct ReactorCheckpointQuery {
    pub agent_id: String,
    pub reactor_name: String,
    pub epoch: i64,
}

/// `GET /v1/agent/reactor/checkpoint` — where the owner starts a reactor
/// from (CLOACINA-T-1319): the last stored checkpoint, whoever stored it.
/// The agent reads it before each start of the reactor's worker.
#[utoipa::path(
    get,
    path = "/v1/agent/reactor/checkpoint",
    summary = "Read a reactor checkpoint",
    description = "The agent that owns a reactor reads the last stored checkpoint before it starts the reactor. An agent that is not the owner at the epoch it names gets 409 and does not start it.",
    tag = "agents",
    params(
        ("agent_id" = String, Query, description = "The calling agent"),
        ("reactor_name" = String, Query, description = "The reactor"),
        ("epoch" = i64, Query, description = "The epoch of the agent's start of the reactor"),
    ),
    responses(
        (status = 200, description = "A `ReactorCheckpointRead`: `protocol_version`, and `state` (base64), absent when no checkpoint is stored", body = Object),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or another key holds the agent. Codes: `insufficient_permissions`, `agent_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The agent is not registered; register again. Codes: `agent_not_registered`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The agent is not the owner of the reactor at that epoch. Codes: `reactor_epoch_stale`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn read_reactor_checkpoint(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    axum::extract::Query(query): axum::extract::Query<ReactorCheckpointQuery>,
) -> Result<Json<cloacina::fleet::ReactorCheckpointRead>, ApiError> {
    use base64::Engine as _;
    require_agent_owner(&state, &auth, &query.agent_id).await?;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let checkpoint = dal
        .reactor_assignments()
        .load_checkpoint(
            &assignment_tenant(&auth),
            &query.reactor_name,
            &query.agent_id,
            query.epoch,
        )
        .await
        .map_err(|e| ApiError::internal_logged("reactor checkpoint read failed", &e))?;
    match checkpoint {
        None => Err(reactor_epoch_stale(&query.reactor_name, query.epoch)),
        Some(state) => Ok(Json(cloacina::fleet::ReactorCheckpointRead {
            protocol_version: AGENT_PROTOCOL_VERSION,
            state: state.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes)),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina::fleet::host_target_triple;

    #[test]
    fn host_target_triple_is_arch_os_format() {
        let t = host_target_triple();
        assert!(t.contains('-'));
        let parts: Vec<&str> = t.split('-').collect();
        assert!(!parts[0].is_empty());
        assert!(!parts[1].is_empty());
    }

    #[test]
    fn require_protocol_version_accepts_current() {
        assert!(require_protocol_version(AGENT_PROTOCOL_VERSION).is_ok());
        assert!(require_protocol_version(AGENT_PROTOCOL_VERSION + 1).is_err());
    }

    #[test]
    fn a_warm_worker_retire_reason_outside_the_list_is_other() {
        assert_eq!(retire_reason_label("idle"), "idle");
        assert_eq!(retire_reason_label("max_jobs"), "max_jobs");
        assert_eq!(retire_reason_label("made-up"), "other");
    }

    /// CLOACINA-T-1086: the release check answers 400
    /// `agent_version_unsupported`; the protocol check takes the range.
    #[test]
    fn an_agent_of_an_unsupported_release_gets_400_with_the_code() {
        use axum::response::IntoResponse;
        assert!(require_agent_release(Some(cloacina_api_types::version::RELEASE)).is_ok());
        let refused = require_agent_release(Some("0.1.0"))
            .unwrap_err()
            .into_response();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        for version in MIN_AGENT_PROTOCOL_VERSION..=AGENT_PROTOCOL_VERSION {
            assert!(require_protocol_version(version).is_ok());
        }
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1072: the log of a reported result holds no task data below
    // trace.
    // -----------------------------------------------------------------------

    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone)]
    struct StringWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for StringWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for StringWriter {
        type Writer = StringWriter;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// What `log_reported_result` writes for `req` with the log at `level`.
    fn logged(level: tracing::Level, req: &AgentResultRequest) -> String {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(StringWriter(buffer.clone()))
            .with_ansi(false)
            .with_max_level(level)
            .finish();
        tracing::subscriber::with_default(subscriber, || log_reported_result(req));
        let bytes = buffer.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    fn report(outcome: AgentOutcome) -> AgentResultRequest {
        AgentResultRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id: "agent-t1072".into(),
            task_execution_id: "7f0c1a52-0000-4000-8000-000000001072".into(),
            attempt: 2,
            dispatch_id: None,
            duration_ms: 41,
            outcome,
            output: Some(cloacina::fleet::AttemptOutput {
                text: "line-from-the-task-output".into(),
                total_bytes: 25,
                cut: false,
            }),
        }
    }

    fn success() -> AgentResultRequest {
        report(AgentOutcome::Success {
            context: serde_json::json!({ "customer_note": "value-from-the-task-context" }),
        })
    }

    fn failure() -> AgentResultRequest {
        report(AgentOutcome::Failure {
            message: "row for robin has text-from-the-task-error".into(),
            classification: cloacina::fleet::FailureClassification::TaskError,
        })
    }

    fn refusal() -> AgentResultRequest {
        report(AgentOutcome::Refused {
            reason: cloacina::fleet::RefusalReason::ArtifactFetchFailed,
            message: "text-from-the-refusal".into(),
        })
    }

    #[test]
    fn the_info_log_of_a_success_names_the_report_and_holds_no_context() {
        let out = logged(tracing::Level::INFO, &success());
        assert!(out.contains("agent reported result"), "{out}");
        assert!(out.contains("agent-t1072"), "{out}");
        assert!(
            out.contains("7f0c1a52-0000-4000-8000-000000001072"),
            "{out}"
        );
        assert!(out.contains("attempt=2"), "{out}");
        assert!(out.contains("duration_ms=41"), "{out}");
        assert!(out.contains("outcome=success"), "{out}");
        // The JSON of the context is 47 bytes.
        assert!(out.contains("payload_bytes=47"), "{out}");
        assert!(
            !out.contains("value-from-the-task-context"),
            "the info log holds a value of the task context: {out}"
        );
        assert!(
            !out.contains("customer_note"),
            "the info log holds a key of the task context: {out}"
        );
    }

    /// CLOACINA-T-1096: a failure's message is in the info line, whole when
    /// it is not longer than the limit.
    #[test]
    fn the_info_log_of_a_failure_names_the_kind_and_holds_a_short_message_whole() {
        let out = logged(tracing::Level::INFO, &failure());
        assert_eq!(out.lines().count(), 1, "{out}");
        assert!(out.contains("agent reported result"), "{out}");
        assert!(out.contains("outcome=failure(TaskError)"), "{out}");
        assert!(
            out.contains("row for robin has text-from-the-task-error"),
            "{out}"
        );
        assert!(!out.contains("[cut:"), "{out}");
    }

    /// A failure whose message is longer than the limit, with task data at
    /// its end.
    fn long_failure() -> AgentResultRequest {
        report(AgentOutcome::Failure {
            message: format!(
                "row for robin failed: {}END-OF-THE-ERROR",
                "é".repeat(cloacina::task_logs::MAX_LOGGED_ERROR_CHARS)
            ),
            classification: cloacina::fleet::FailureClassification::TaskError,
        })
    }

    /// CLOACINA-T-1096: the same cut as the dispatcher's "Task failed" line.
    #[test]
    fn the_info_log_of_a_failure_holds_a_long_message_cut() {
        let out = logged(tracing::Level::INFO, &long_failure());
        assert!(out.contains("outcome=failure(TaskError)"), "{out}");
        assert!(out.contains("row for robin failed: ééé"), "{out}");
        assert!(
            !out.contains("END-OF-THE-ERROR"),
            "the info log holds the whole error message of the task: {out}"
        );
        // 22 characters of text, 300 of `é`, 16 of the end.
        assert!(out.contains("... [cut: 300 of 338 characters]"), "{out}");
    }

    /// The line of a success has no `error` field.
    #[test]
    fn the_info_log_of_a_success_has_no_error_field() {
        let out = logged(tracing::Level::INFO, &success());
        assert!(!out.contains("error="), "{out}");
    }

    /// `--verbose` is debug: it shows a refusal, and still no context, no
    /// full message of a long failure and no message of a refusal.
    #[test]
    fn the_debug_log_holds_no_context_and_no_full_message() {
        for req in [success(), long_failure(), refusal()] {
            let out = logged(tracing::Level::DEBUG, &req);
            assert!(out.contains("agent reported result"), "{out}");
            for data in [
                "value-from-the-task-context",
                "END-OF-THE-ERROR",
                "text-from-the-refusal",
            ] {
                assert!(!out.contains(data), "the debug log holds {data}: {out}");
            }
        }
        let out = logged(tracing::Level::DEBUG, &refusal());
        assert!(
            out.contains("outcome=refused(ArtifactFetchFailed)"),
            "{out}"
        );
        // A refusal is not in the info log.
        assert_eq!(logged(tracing::Level::INFO, &refusal()), "");
    }

    /// Trace is the one level with the full outcome.
    #[test]
    fn the_trace_log_holds_the_full_outcome() {
        assert!(logged(tracing::Level::TRACE, &success()).contains("value-from-the-task-context"));
        assert!(logged(tracing::Level::TRACE, &failure()).contains("text-from-the-task-error"));
        assert!(logged(tracing::Level::TRACE, &long_failure()).contains("END-OF-THE-ERROR"));
        assert!(logged(tracing::Level::TRACE, &refusal()).contains("text-from-the-refusal"));
    }

    /// CLOACINA-T-1091: no level, trace included, holds the task's output.
    #[test]
    fn no_log_level_holds_the_output() {
        for level in [
            tracing::Level::INFO,
            tracing::Level::DEBUG,
            tracing::Level::TRACE,
        ] {
            for req in [success(), failure(), refusal()] {
                let out = logged(level, &req);
                assert!(
                    !out.contains("line-from-the-task-output"),
                    "{level} holds the output: {out}"
                );
            }
        }
    }
}
