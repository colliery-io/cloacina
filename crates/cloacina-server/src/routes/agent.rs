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

//! The HTTP endpoints of the agent fleet (COLLIERY-I-0113 / CLOACINA-T-0631).
//!
//! - `POST /v1/agent/register`: an agent registers its target triple and capacity.
//! - `POST /v1/agent/heartbeat`: a periodic liveness and capacity update.
//! - `POST /v1/agent/result`: an agent reports the outcome of a work packet.
//! - `GET  /v1/agent/artifact/{digest}`: a content-addressed artifact fetch.
//!
//! The substrate pushes work packets from the server to the agent (recipient =
//! `agent:<agent_id>`). The result endpoint sends the outcome through the
//! `FleetCoordinator` to the `FleetExecutor` that waits for it. The executor
//! writes it through the shared [`cloacina::executor::TaskResultHandler`]
//! (CLOACINA-T-0630, CLOACINA-T-0633).

use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use cloacina::security::ownership::{AgentOwner, Principal, Refusal};
use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AgentHeartbeatRequest, AgentHeartbeatResponse, AgentKeyRenewRequest,
    AgentKeyRenewResponse, AgentKeyReplenishRequest, AgentKeyReplenishResponse, AgentOutcome,
    AgentRegisterRequest, AgentRegisterResponse, AgentResultRequest, AgentResultResponse,
    AgentUndecodableRequest, AgentUndecodableResponse, EphemeralKeyEntry,
    MIN_AGENT_PROTOCOL_VERSION,
};
use tracing::{debug, info, warn};
use uuid::Uuid;

use cloacina_service_dal::FleetAgentRegistration;

use crate::AppState;
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::json_body::ApiJson;
use cloacina_service_dal::ServiceDal;

/// CLOACINA-T-0861 / D-5: the target size of the one-time key pool that the
/// server holds for an agent. When use takes the pool below this size, the
/// heartbeat answer asks the agent to add keys up to it. The agent has the same
/// target.
pub(crate) const AGENT_KEY_POOL_TARGET: usize = 32;

/// CLOACINA-T-1172: the most one-time keys that the server holds for one
/// agent. The server cuts a larger top-up to this size. Thus an agent cannot
/// grow the shared table without end. Twice the target leaves room for an
/// agent of the previous minor during a roll, which adds keys by its own count.
pub(crate) const AGENT_KEY_POOL_MAX: usize = 2 * AGENT_KEY_POOL_TARGET;

// `server_host_target_triple` moved to `cloacina_fleet_protocol::host_target_triple`
// in CLOACINA-T-0632 so server + agent compute it from the same code (the OQ-6
// fail-closed comparison is exact-string and depends on this).

/// The agent protocol numbers that this server accepts. It is a range, so an
/// agent of the previous minor keeps working when the number moves
/// (CLOACINA-T-1086).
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

/// The release of the agent (CLOACINA-T-1086). The server accepts its own
/// minor and the minor before. Other releases get 400
/// `agent_version_unsupported` with both releases. The roster gets no write.
fn require_agent_release(agent_version: Option<&str>) -> Result<(), ApiError> {
    use cloacina_api_types::version::{AGENT_VERSION_UNSUPPORTED, RELEASE, check_agent_release};
    check_agent_release(RELEASE, agent_version)
        .map_err(|message| ApiError::bad_request(AGENT_VERSION_UNSUPPORTED, message))
}

/// The caller key as the ownership rules see it
/// ([`cloacina::security::ownership`]). A renewed agent key counts as the first
/// key of its line (CLOACINA-T-1488). Thus the agent keeps its id. A report
/// under the old key and one under the new key are both from its holder.
pub(crate) fn principal_of(auth: &AuthenticatedKey) -> Principal {
    Principal {
        key_id: auth.renewed_from.unwrap_or(auth.key_id),
        tenant_id: auth.tenant_id.clone(),
        is_admin: auth.is_admin,
    }
}

/// Refuses an agent-protocol call unless the caller key holds the agent
/// (CLOACINA-T-1050, CLOACINA-T-1051; the rule is
/// [`Principal::may_act_as_agent`]). Returns the owner of the roster row.
///
/// - No row has the id: 404 `agent_not_registered`. The agent registers
///   again.
/// - The row is in another tenant, or another key holds it: 403
///   `agent_access_denied`, one answer for both.
///
/// A platform admin key gets no bypass. The function reads the row from the
/// roster in the database (CLOACINA-T-0916). Thus the answer is the same on each
/// replica.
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
///
/// # Errors
///
/// Returns `ApiError` 400 when the server does not accept the protocol version
/// or the agent release. Returns 403 when the key has no tenant. Returns 409 when another
/// key holds the agent id. Returns 500 when the registry write fails.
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
// Cognitive complexity 32 (limit 25), 4 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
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

    // CLOACINA-T-0861 / D-5 — seed the server-side one-time key pool from the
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

    // CLOACINA-T-0916: the roster row is DB-backed (visible to every replica);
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
        // Operator-configured (CLOACINA-T-0639); defaults to
        // DEFAULT_HEARTBEAT_INTERVAL_SECONDS. The agent heartbeats at this rate
        // and the server's liveness sweeper uses the same basis.
        heartbeat_interval_seconds: state.agent_heartbeat_interval_seconds,
        key_expires_at,
    }))
}

/// Adds the worker process counts of an agent to the server's metrics
/// (CLOACINA-T-1126). The function counts a retire reason that is not in the
/// known list as `other`. Thus an agent cannot make new label values.
fn record_worker_counts(counts: &cloacina_fleet_protocol::AgentWorkerCounts) {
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

/// The metric label of a retire reason of a warm worker process: a known
/// reason, else `other`.
fn retire_reason_label(reason: &str) -> &'static str {
    cloacina_fleet_protocol::WARM_RETIRE_REASONS
        .iter()
        .copied()
        .find(|known| *known == reason)
        .unwrap_or("other")
}

/// `POST /v1/agent/heartbeat`
///
/// # Errors
///
/// Returns `ApiError` 400 when the server does not accept the protocol
/// version. Returns 403 when another key holds the agent. Returns 404 when the
/// roster has no such agent. Returns 500 when a roster read or write fails.
#[utoipa::path(
    post,
    path = "/v1/agent/heartbeat",
    summary = "Agent heartbeat",
    description = "Sent every few seconds: the capacity of the agent and the pushes it works on. The answer can ask for more one-time keys, and for a renewal of the API key.",
    tag = "agents",
    request_body(content = Object, description = "An `AgentHeartbeatRequest`: `protocol_version`, `agent_id`, `in_flight`, `available_capacity`, `in_flight_push_ids`, `worker_counts`"),
    responses(
        (status = 200, description = "Taken. An `AgentHeartbeatResponse`: `protocol_version`, `replenish_keys`, the number of one-time keys the server asks the agent to add, and `renew_key`, true when the agent must renew its API key", body = Object),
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

    // CLOACINA-T-0916: heartbeat lands in the DB-backed roster, so it succeeds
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
            cloacina_fleet_protocol::AGENT_RECIPIENT_PREFIX,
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
    // CLOACINA-T-0861 / D-5 — tell the agent how many one-time keys to top up if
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
        renew_key: key_is_due(&auth),
    }))
}

/// Whether the key of an agent call is due for its renewal (CLOACINA-T-1488).
fn key_is_due(auth: &AuthenticatedKey) -> bool {
    crate::actuator::docker::agent_key_renews(
        &auth.name,
        auth.tenant_id.as_deref(),
        auth.expires_at,
        crate::actuator::agent_key_expiry(),
        chrono::Utc::now(),
    )
}

/// `POST /v1/agent/key`: a new API key for the agent, with no restart
/// (CLOACINA-T-1488).
///
/// The server asks for the call with `renew_key` in a heartbeat answer. Only
/// a key that the Kubernetes actuator made, or one renewed from it, renews, and
/// only inside its rotation window. The old key stays valid: the work that
/// runs, and a call whose answer got lost, can still use it.
///
/// # Errors
///
/// Returns `ApiError` 400 when the server does not accept the protocol
/// version. Returns 403 when another key holds the agent. Returns 404 when the
/// roster has no such agent. Returns 409 when the key does not renew now.
/// Returns 500 when a read or the write of the key fails.
#[utoipa::path(
    post,
    path = "/v1/agent/key",
    summary = "Renew the key of the agent",
    description = "Gives the agent a new API key when its key is due for rotation. The heartbeat answer asks for the call with `renew_key`. The old key stays valid until it expires or a person revokes it.",
    tag = "agents",
    request_body(content = Object, description = "An `AgentKeyRenewRequest`: `protocol_version` and `agent_id`"),
    responses(
        (status = 200, description = "An `AgentKeyRenewResponse`: `protocol_version`, `api_key`, the new key, shown one time, and `key_expires_at`", body = Object),
        (status = 400, description = "The protocol version is not one the server supports. Codes: `protocol_version_mismatch`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not an agent key, or another key holds the agent. Codes: `insufficient_permissions`, `agent_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The agent is not registered; register again. Codes: `agent_not_registered`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The key is not due for rotation, or a person made it. Codes: `agent_key_not_due`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn renew_key(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    ApiJson(req): ApiJson<AgentKeyRenewRequest>,
) -> Result<Json<AgentKeyRenewResponse>, ApiError> {
    require_protocol_version(req.protocol_version)?;
    require_agent_owner(&state, &auth, &req.agent_id).await?;
    let refused = || {
        ApiError::conflict(
            "agent_key_not_due",
            "this key is not due for rotation, or the server does not renew it",
        )
    };
    if !key_is_due(&auth) {
        return Err(refused());
    }
    // The key row, not the key cache: a key that a person revoked a moment ago
    // renews no more.
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let old = dal
        .api_keys()
        .get_key(auth.key_id)
        .await
        .map_err(|e| ApiError::internal_logged("agent key lookup failed", &e))?
        .filter(|key| key.is_live(chrono::Utc::now()))
        .ok_or_else(refused)?;
    let renewed =
        crate::actuator::docker::renew_agent_key(&dal, &old, crate::actuator::agent_key_expiry())
            .await
            .map_err(|e| ApiError::internal_logged("agent key renewal failed", &e))?;
    info!(
        agent_id = %req.agent_id,
        old_key = %auth.name,
        new_key_id = %renewed.id,
        tenant = ?auth.tenant_id,
        "agent key renewed; the agent goes on with no restart"
    );
    Ok(Json(AgentKeyRenewResponse {
        protocol_version: AGENT_PROTOCOL_VERSION,
        api_key: renewed.plaintext,
        key_expires_at: renewed.expires_at.to_rfc3339(),
    }))
}

/// `POST /v1/agent/keys`: CLOACINA-T-0861 / D-5, the top-up of the one-time key
/// pool.
///
/// The agent adds new [`EphemeralKeyEntry`] values to its pool on the server.
/// It does this on the replenish signal of the heartbeat, or before the signal.
/// The server removes duplicates by `key_id`. It refuses an unknown agent (the
/// agent must register again). It also refuses a key that does not hold the
/// agent, because the server wraps the secrets of the agent to these keys.
///
/// # Errors
///
/// Returns `ApiError` 400 when the server does not accept the protocol
/// version. Returns 403 when another key holds the agent. Returns 404 when the
/// roster has no such agent. Returns 500 when the count or the top-up of the
/// key pool fails.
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
    // CLOACINA-T-0916: registration is checked against the DB-backed roster (any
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
/// Sends the outcome of the agent to the `FleetCoordinator`. Then the
/// `FleetExecutor::execute` call that waits for this `task_execution_id` wakes
/// up. It writes the result through `TaskResultHandler::handle_outcome`. If no
/// executor waits on this replica, the server stores the report in the fleet
/// result inbox. The replica that dispatched the task then takes it
/// (CLOACINA-T-1015).
///
/// A report that nobody waits for changes no state. Such a report is a stale
/// duplicate after a retry, or a report whose replica stopped. When the server
/// can neither forward nor store a report, it answers with a 5xx. The agent
/// then sends the report again.
///
/// CLOACINA-T-1050: the caller key must hold the agent that the report names.
/// An unknown agent id gets 404, and the agent of another key gets 403. The
/// wait then takes the report only if it comes from the tenant and the agent of
/// its packet. The report must also carry the dispatch id of the packet
/// ([`cloacina::security::ownership::DispatchTarget::check_report`]).
///
/// # Errors
///
/// Returns `ApiError` 400 when the server does not accept the protocol
/// version, or when `task_execution_id` is not a UUID. Returns 403 when another
/// key holds the agent. Returns 404 when the roster has no such agent. Returns 500 when the
/// server can neither forward nor store the report.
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

    // CLOACINA-T-0780: a refusal is an EXPECTED fail-closed outcome — and now rare,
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
/// the push by its delivery-outbox id. The server reads its own row. The
/// dispatch of that packet ends with a failure that names a probable version
/// mismatch. The retry policy of the task decides the next run, and a poll ends
/// with the error (`crate::fleet_coordinator::fail_undecodable_packet`).
///
/// The caller key must hold the agent, as for a result. The row must be for
/// that agent in its tenant, as for an ack. A row of another recipient or
/// tenant and an unknown row id get the same 404 `delivery_row_not_found`, and
/// nothing changes. A 5xx makes the agent send the message again.
///
/// # Errors
///
/// Returns `ApiError` 400 when the server does not accept the protocol
/// version, or when the row holds no work packet. Returns 403 when another key
/// holds the agent. Returns 404 when the roster has no such agent, or when no
/// row of this agent has the id. Returns 500 when the server cannot record the failure.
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

/// The database that holds the packages that the caller can fetch
/// (CLOACINA-T-0781, CLOACINA-T-1016). The packages of a tenant are in ITS
/// schema. Thus the three content-addressed fetch routes below must all read
/// there:
///
/// - a tenant key reads the database of its own tenant. `resolve("public")` is
///   the admin schema, so a key of the `public` tenant reads public;
/// - a platform admin key (no tenant) reads the admin schema;
/// - a key with no tenant that is not a platform admin reads nothing.
///
/// When a tenant database does not resolve, the result is an error. The admin
/// schema never replaces it, because that gives the public packages to a
/// tenant key.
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

/// `GET /v1/agent/artifact/{digest}`: a content-addressed cdylib fetch.
///
/// Returns the raw cdylib bytes of the `workflow_packages` row with
/// `content_hash == digest` and `build_status == 'success'`. It reads the
/// caller's tenant (see `caller_package_db`). A digest of another tenant
/// gets 404, the same as an unknown digest.
///
/// # Errors
///
/// Returns `ApiError` 403 when the key has no tenant and is not a platform
/// admin key. Returns 404 when no built package has this digest. Returns 500
/// when the tenant database or the lookup fails.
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

/// `GET /v1/agent/source/{digest}`: a content-addressed fetch of the package
/// SOURCE (CLOACINA-T-0716). Returns the uploaded `.cloacina` archive of the
/// package whose active build has `content_hash == digest`. Python packages use
/// it. They have no cdylib (`/artifact/{digest}` is empty). Thus the agent
/// fetches the archive and imports the `workflow/` + `vendor/` tree through
/// PyO3. Reads the caller's tenant, as `fetch_artifact` does.
///
/// # Errors
///
/// Returns `ApiError` 403 when the key has no tenant and is not a platform
/// admin key. Returns 404 when no package has this digest. Returns 500 when
/// the tenant database or the lookup fails.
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

/// `GET /v1/agent/python-vendor/{digest}?platform=<arch>-<os>`: the
/// dependencies that the compiler vendored for the agent's platform
/// (CLOACINA-T-1073). The package is the Python package whose active build has
/// `content_hash == digest`. The body is the archive that the agent's loader
/// unpacks into `vendor/<platform>/`.
///
/// 204: the package has no vendored set for this platform. The package ships
/// its own `vendor/` folder, or has no dependencies, or the compiler did not
/// vendor for this platform. 404: the caller's tenant has no such package.
/// Reads the caller's tenant, as `fetch_artifact` does.
///
/// # Errors
///
/// Returns `ApiError` 400 when the `platform` query parameter is absent or
/// empty. Returns 403 when the key has no tenant and is not a platform admin
/// key. Returns 404 when no built package has this digest. Returns 500 when
/// the tenant database or a lookup fails.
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

/// One constructor provider of a package, in an [`AgentProvidersResponse`].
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
    /// The constructor providers of the package for the `target_triple` of the
    /// agent. The list is empty when the package uses no constructors.
    pub providers: Vec<AgentProviderEntry>,
}

/// `GET /v1/agent/providers/{digest}`: the CONSTRUCTOR PROVIDERS in the
/// package whose active build has `content_hash == digest` (CLOACINA-T-0838).
/// Agents fetch these with the artifact. Then their load path resolves
/// `constructor!` nodes as Step 5b of the server's reconciler does. It unpacks
/// the providers, sets the provider search path, and loads each node. An empty
/// list means that the package uses no constructors. Reads the caller's tenant,
/// as `fetch_artifact` does.
///
/// # Errors
///
/// Returns `ApiError` 403 when the key has no tenant and is not a platform
/// admin key. Returns 404 when no built package has this digest. Returns 500
/// when the tenant database or a provider lookup fails.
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

    // CLOACINA-T-0908: select rows for the requesting agent's arch. Agents send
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

/// `GET /v1/agents`: a snapshot of the agent roster for operators (admin
/// only). COLLIERY-I-0123 / WS-0b. CLOACINA-T-0916: the route reads the roster in
/// the database, filtered by the time of the last heartbeat. Thus the list
/// shows the FULL fleet, whatever replica each agent registered with.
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
        // CLOACINA-T-0785: tenant-admins see only their own tenant's agents; god sees all.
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
/// The info line (debug for a refusal) names the report. It gives the agent,
/// the task, the attempt, the kind of outcome and the size of its payload. For
/// a failure, it also holds the error message, cut to
/// [`cloacina::task_logs::MAX_LOGGED_ERROR_CHARS`] characters. That is the rule
/// of the "Task failed" line of the dispatcher. The context of a success, the
/// full message of a failure and the message of a refusal are task data. Only
/// the trace line holds them, and an operator must turn it on.
// Cognitive complexity 26 (limit 25), 5 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
fn log_reported_result(req: &AgentResultRequest) {
    let failure_message = match &req.outcome {
        AgentOutcome::Failure { message, .. } => Some(cloacina::task_logs::error_for_log(message)),
        _ => None,
    };
    let (kind, payload_bytes) = match &req.outcome {
        AgentOutcome::Success { context, .. } => (
            "success".to_string(),
            serde_json::to_string(context).map(|s| s.len()).unwrap_or(0),
        ),
        AgentOutcome::Failure {
            message,
            classification,
            ..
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

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_fleet_protocol::host_target_triple;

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
    /// `agent_version_unsupported`. The protocol check accepts the range.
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
            output: Some(cloacina_fleet_protocol::AttemptOutput {
                text: "line-from-the-task-output".into(),
                total_bytes: 25,
                cut: false,
            }),
        }
    }

    fn success() -> AgentResultRequest {
        report(AgentOutcome::Success {
            context: serde_json::json!({ "customer_note": "value-from-the-task-context" }),
            removed_keys: Vec::new(),
        })
    }

    fn failure() -> AgentResultRequest {
        report(AgentOutcome::Failure {
            message: "row for robin has text-from-the-task-error".into(),
            classification: cloacina_fleet_protocol::FailureClassification::TaskError,
            retry_hint: None,
        })
    }

    fn refusal() -> AgentResultRequest {
        report(AgentOutcome::Refused {
            reason: cloacina_fleet_protocol::RefusalReason::ArtifactFetchFailed,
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

    /// CLOACINA-T-1096: the info line holds the message of a failure. It holds
    /// the full message when the message is not longer than the limit.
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

    /// A failure whose message is longer than the limit, with task data at its
    /// end.
    fn long_failure() -> AgentResultRequest {
        report(AgentOutcome::Failure {
            message: format!(
                "row for robin failed: {}END-OF-THE-ERROR",
                "é".repeat(cloacina::task_logs::MAX_LOGGED_ERROR_CHARS)
            ),
            classification: cloacina_fleet_protocol::FailureClassification::TaskError,
            retry_hint: None,
        })
    }

    /// CLOACINA-T-1096: the same cut as the "Task failed" line of the dispatcher.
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

    /// `--verbose` is debug. It shows a refusal. It still shows no context, no
    /// full message of a long failure, and no message of a refusal.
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

    /// Trace is the only level with the full outcome.
    #[test]
    fn the_trace_log_holds_the_full_outcome() {
        assert!(logged(tracing::Level::TRACE, &success()).contains("value-from-the-task-context"));
        assert!(logged(tracing::Level::TRACE, &failure()).contains("text-from-the-task-error"));
        assert!(logged(tracing::Level::TRACE, &long_failure()).contains("END-OF-THE-ERROR"));
        assert!(logged(tracing::Level::TRACE, &refusal()).contains("text-from-the-refusal"));
    }

    /// CLOACINA-T-1091: no level, trace included, holds the output of the task.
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
