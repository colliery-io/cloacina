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

//! The WebSocket handlers of the accumulator and reactor endpoints.
//!
//! - `/v1/ws/accumulator/{name}`: external producers push events to accumulators
//! - `/v1/ws/reactor/{name}`: operators send manual commands to reactors
//!
//! The `guard` middleware authenticates and authorizes the upgrade request, as
//! for a REST route (CLOACINA-T-1055). It accepts a bearer key or a single-use
//! ticket, then applies the row of the route in the authorization table. The
//! handlers read the key from the request extensions. The handler checks and
//! audits a reactor command that changes state when the command arrives.

use axum::{
    Extension,
    extract::{Path, State, WebSocketUpgrade},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use tracing::{debug, info, warn};

use cloacina::computation_graph::SourceName;
use cloacina::computation_graph::types::InputCache;
use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope, KeyContext};
use cloacina::reactor::runtime::{ManualCommand, ReactorCommand, ReactorResponse};

use super::auth::AuthenticatedKey;
use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::authz::{DENY_ROLE, Permission, authorize_caller};
use crate::routes::error::ApiError;

/// The query parameter of a single-use ticket on a WebSocket upgrade.
///
/// In a browser, a WebSocket client cannot set custom headers on the upgrade
/// request. Thus the server accepts a **ticket** (not an API key) as a query
/// parameter:
/// `ws://host/v1/ws/accumulator/alpha?token=<ticket>`
///
/// A client gets a ticket from `POST /auth/ws-ticket`. A ticket is for one use
/// and has a short TTL. The server does NOT accept a raw API key in a query
/// parameter.
#[derive(Deserialize)]
pub struct WsAuthQuery {
    /// The single-use ticket from `POST /auth/ws-ticket`. `None` when the query
    /// has no `token`.
    pub token: Option<String>,
}

/// Adds one to the `cloacina_ws_auth_failures_total` counter, with a bounded
/// `reason` label. The four documented reasons (see COLLIERY-I-0098 / CLOACINA-T-0588) are
/// `ticket_expired`, `invalid_key`, `tenant_mismatch` and `not_authorized`.
pub(crate) fn record_ws_auth_failure(reason: &'static str) {
    metrics::counter!(
        "cloacina_ws_auth_failures_total",
        "reason" => reason,
    )
    .increment(1);
}

/// Records one WebSocket message in or out. `endpoint` is the bounded
/// `{accumulator, reactor}` enum. `direction` is `{in, out}`.
fn record_ws_message(endpoint: &'static str, direction: &'static str) {
    metrics::counter!(
        "cloacina_ws_messages_total",
        "endpoint" => endpoint,
        "direction" => direction,
    )
    .increment(1);
}

/// An RAII guard for `cloacina_ws_connections_active`. It adds one at
/// construction, and subtracts one on Drop. Thus a panic or an early return in the
/// handler still releases the slot. This keeps the gauge free of the leak
/// bugs that caused CLOACINA-T-0534.
struct WsConnectionGuard {
    endpoint: &'static str,
}

impl WsConnectionGuard {
    fn new(endpoint: &'static str) -> Self {
        metrics::gauge!(
            "cloacina_ws_connections_active",
            "endpoint" => endpoint,
        )
        .increment(1.0);
        Self { endpoint }
    }
}

impl Drop for WsConnectionGuard {
    fn drop(&mut self) {
        metrics::gauge!(
            "cloacina_ws_connections_active",
            "endpoint" => self.endpoint,
        )
        .decrement(1.0);
    }
}

/// A connection for an accumulator whose reactor another replica owns, when
/// that replica did not publish an owner address yet (CLOACINA-T-0851).
struct ForeignReactor {
    /// The tenant of the reactor. The server writes the frames of the connection
    /// for this tenant, not for the tenant of the key. An admin key has no tenant
    /// (CLOACINA-T-1053).
    tenant_id: Option<String>,
}

/// The URL of the accumulator WebSocket on the replica at `owner_addr`: the
/// `Location` of the handshake redirect. It is the path of the route
/// `/v1/ws/accumulator/{name}`.
fn accumulator_ws_location(owner_addr: &str, name: &str) -> String {
    format!(
        "{}/v1/ws/accumulator/{}",
        owner_addr.trim_end_matches('/'),
        name
    )
}

/// The WebSocket handler of the accumulator endpoints.
///
/// `GET /v1/ws/accumulator/{name}`: upgrades to a WebSocket after the API key
/// check. When another replica owns the reactor, the handler redirects the
/// handshake to that replica. Else it checks the endpoint authorization. Then
/// `handle_accumulator_socket` sends each message to the accumulators of this
/// name.
#[utoipa::path(
    get,
    path = "/v1/ws/accumulator/{name}",
    summary = "Open an accumulator stream",
    description = "Upgrades to a WebSocket that pushes events into an accumulator. Send the key as a bearer header, or a ticket in `?token=`. When another replica runs the reactor of the accumulator, the server answers 307 to that replica before the upgrade. The frames are in the WebSocket Protocol reference.",
    tag = "websockets",
    params(
        ("name" = String, Path, description = "Accumulator name"),
        ("token" = Option<String>, Query, description = "A single-use ticket from `POST /v1/auth/ws-ticket`, for a client that cannot set the `Authorization` header"),
    ),
    responses(
        (status = 101, description = "Switched to the WebSocket protocol. The client sends events for the accumulator"),
        (status = 307, description = "Another replica runs the reactor of this accumulator. `Location` gives its URL; connect there"),
        (status = 400, description = "Not a WebSocket upgrade request (plain text from the web framework, not the error envelope)"),
        (status = 401, description = "No bearer key and no ticket, or the key or the ticket is not valid. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission, or the policy of the accumulator does not allow the key. Codes: `insufficient_permissions`, `endpoint_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
// Cognitive complexity 38 (limit 25), 10 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn accumulator_ws(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Extension(auth): Extension<AuthenticatedKey>,
    ws: WebSocketUpgrade,
) -> Response {
    // CLOACINA-T-1320: with the graph runner the accumulator is on an agent.
    // The name is looked for in the key's own tenant; each frame becomes an
    // outbox row for the reactor's owner agent.
    if let Some(assigner) = crate::reactor_assigner::current() {
        // A key of a tenant: that tenant's accumulators. A platform admin
        // key with no tenant: the one tenant that has the name.
        let tenant = if auth.tenant_id.is_some() || auth.is_admin {
            assigner
                .reactor_of_accumulator(auth.tenant_id.as_deref(), &name)
                .await
                .ok()
                .flatten()
                .map(|row| row.tenant_id)
        } else {
            None
        };
        let Some(tenant) = tenant else {
            record_ws_auth_failure("tenant_mismatch");
            return ApiError::forbidden(
                "endpoint_access_denied",
                format!("not authorized for accumulator '{}'", name),
            )
            .into_response();
        };
        info!(accumulator = %name, key = %auth.name, "WebSocket upgrade accepted for accumulator (graph runner)");
        return ws.on_upgrade(move |socket| {
            handle_runner_accumulator_socket(socket, name, auth, tenant, assigner)
        });
    }
    // CLOACINA-T-1312: an accumulator in service that this replica has not
    // loaded yet is loaded before the handshake is checked.
    crate::routes::health_graphs::load_accumulator_if_missing(&state, &auth, &name).await;
    let ctx = KeyContext {
        key_id: &auth.key_id,
        tenant_id: auth.tenant_id.as_deref(),
        is_admin: auth.is_admin,
    };

    // CLOACINA-T-0851 / CLOACINA-A-0012 Amendment 3: if another replica owns the reactor
    // hosting this accumulator, redirect at the HANDSHAKE. The upgrade request
    // is ordinary HTTP, so a 307 here steers the client to the owner ONCE, and
    // the connection then stays pinned there for its lifetime — every
    // subsequent frame is an in-process channel send on the owner. A connection
    // accepted here instead would pay a per-event forward forever; a redirect
    // mid-stream is impossible (WS clients only follow redirects pre-upgrade).
    //
    // Runs BEFORE the local auth check, which fails CLOSED for foreign
    // accumulators (no local registration → no policy — observed live as a 403
    // at the non-owner for an inject the owner accepted with 200). Guarded by
    // the equivalent authz — admin, or tenant-match — so the redirect does not
    // become an unauthenticated probe for reactor placement. A key with no
    // tenant that is not an admin matches no reactor (CLOACINA-T-1053).
    // Checked BEFORE on_upgrade — after acceptance the 307 can never be sent.
    //
    let mut known_foreign: Option<ForeignReactor> = None;
    if let Some(reactor_key) = state
        .graph_scheduler
        .foreign_reactor_for_accumulator(
            cloacina::TenantScope {
                tenant_id: ctx.tenant_id,
                is_admin: ctx.is_admin,
            },
            &name,
        )
        .await
    {
        let authorized = ctx.may_act_for(reactor_key.tenant_id.as_deref());
        if authorized {
            let dal = cloacina::dal::unified::DAL::new(state.database.clone());
            match dal
                .reactor_owner_addresses()
                .lookup(reactor_key.tenant_id.as_deref(), &reactor_key.name)
                .await
            {
                Ok(Some(owner_addr)) => {
                    let location = accumulator_ws_location(&owner_addr, &name);
                    info!(
                        accumulator = %name,
                        owner = %location,
                        "accumulator owned by another replica; redirecting WS handshake"
                    );
                    return Response::builder()
                        .status(axum::http::StatusCode::TEMPORARY_REDIRECT)
                        .header(axum::http::header::LOCATION, location)
                        .body(axum::body::Body::empty())
                        .unwrap_or_else(|_| {
                            ApiError::internal("redirect construction failed").into_response()
                        });
                }
                // No address published (mid-takeover) — accept the connection in
                // fallback mode: frames go through the inject path (local try,
                // then durable outbox), so events are slow but never lost. The
                // client's next reconnect gets the redirect once the new owner
                // publishes.
                Ok(None) => {
                    known_foreign = Some(ForeignReactor {
                        tenant_id: reactor_key.tenant_id.clone(),
                    });
                }
                Err(e) => {
                    warn!(accumulator = %name, "owner-address lookup failed: {e}");
                }
            }
        }
    }

    // Per-endpoint authorization check (skipped only when the connection is
    // already known-foreign and authorized above — there is no local policy to
    // consult for an endpoint this replica does not host).
    if known_foreign.is_none()
        && let Err(_e) = state
            .endpoint_registry
            .check_accumulator_auth(&name, &ctx)
            .await
    {
        record_ws_auth_failure("tenant_mismatch");
        return ApiError::forbidden(
            "endpoint_access_denied",
            format!("not authorized for accumulator '{}'", name),
        )
        .into_response();
    }

    info!(
        accumulator = %name,
        key = %auth.name,
        "WebSocket upgrade accepted for accumulator"
    );

    let registry = state.endpoint_registry.clone();
    let dal = cloacina::dal::unified::DAL::new(state.database.clone());
    ws.on_upgrade(move |socket| {
        handle_accumulator_socket(socket, name, auth, registry, dal, known_foreign)
    })
}

/// The WebSocket handler of the reactor endpoints.
///
/// `GET /v1/ws/reactor/{name}`: upgrades to a WebSocket after the API key
/// check. The handler checks the endpoint authorization. Then
/// `handle_reactor_socket` runs each reactor command and sends back its answer.
#[utoipa::path(
    get,
    path = "/v1/ws/reactor/{name}",
    summary = "Open a reactor stream",
    description = "Upgrades to a WebSocket that reads the state of a reactor and sends it commands. Send the key as a bearer header, or a ticket in `?token=`. The upgrade needs read access; each fire, pause or resume command is checked on its own. The frames are in the WebSocket Protocol reference.",
    tag = "websockets",
    params(
        ("name" = String, Path, description = "Reactor name"),
        ("token" = Option<String>, Query, description = "A single-use ticket from `POST /v1/auth/ws-ticket`, for a client that cannot set the `Authorization` header"),
    ),
    responses(
        (status = 101, description = "Switched to the WebSocket protocol. The client sends reactor commands and reads the state"),
        (status = 400, description = "Not a WebSocket upgrade request (plain text from the web framework, not the error envelope)"),
        (status = 401, description = "No bearer key and no ticket, or the key or the ticket is not valid. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission, or the policy of the reactor does not allow the key. Codes: `insufficient_permissions`, `endpoint_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn reactor_ws(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Extension(auth): Extension<AuthenticatedKey>,
    ws: WebSocketUpgrade,
) -> Response {
    // CLOACINA-T-1321: with the graph runner the reactor is on an agent. The
    // key must be able to see it; its commands go to the owner agent.
    if let Some(assigner) = crate::reactor_assigner::current() {
        if crate::routes::health_graphs::runner_reactor(&assigner, &auth, &name)
            .await
            .is_err()
        {
            record_ws_auth_failure("tenant_mismatch");
            return ApiError::forbidden(
                "endpoint_access_denied",
                format!("not authorized for reactor '{}'", name),
            )
            .into_response();
        }
        info!(reactor = %name, key = %auth.name, "WebSocket upgrade accepted for reactor (graph runner)");
        let registry = state.endpoint_registry.clone();
        return ws
            .on_upgrade(move |socket| handle_reactor_socket(socket, name, auth, registry, state));
    }
    // CLOACINA-T-1312: a reactor in service that this replica has not loaded
    // yet is loaded before the handshake is checked.
    crate::routes::health_graphs::load_reactor_if_missing(&state, &auth, &name).await;
    // Per-endpoint authorization check
    let ctx = KeyContext {
        key_id: &auth.key_id,
        tenant_id: auth.tenant_id.as_deref(),
        is_admin: auth.is_admin,
    };
    if let Err(_e) = state
        .endpoint_registry
        .check_reactor_auth(&name, &ctx)
        .await
    {
        record_ws_auth_failure("tenant_mismatch");
        return ApiError::forbidden(
            "endpoint_access_denied",
            format!("not authorized for reactor '{}'", name),
        )
        .into_response();
    }

    info!(
        reactor = %name,
        key = %auth.name,
        "WebSocket upgrade accepted for reactor"
    );

    let registry = state.endpoint_registry.clone();
    ws.on_upgrade(move |socket| handle_reactor_socket(socket, name, auth, registry, state))
}

/// The accumulator socket of a reactor that runs on an agent (CLOACINA-T-1320).
/// Each binary frame becomes an outbox row for the owner agent of the reactor,
/// in the order of the frames. When the server cannot send a frame, it closes
/// the socket with 4404, as for an accumulator that does not exist.
// Cognitive complexity 28 (limit 25), 7 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn handle_runner_accumulator_socket(
    mut socket: axum::extract::ws::WebSocket,
    name: String,
    auth: AuthenticatedKey,
    tenant: String,
    assigner: std::sync::Arc<crate::reactor_assigner::ReactorAssigner>,
) {
    use crate::reactor_assigner::EventRoute;
    debug!(accumulator = %name, key = %auth.name, "accumulator WebSocket connected (graph runner)");
    let _conn_guard = WsConnectionGuard::new("accumulator");
    while let Some(msg) = socket.recv().await {
        match msg {
            Ok(axum::extract::ws::Message::Binary(data)) => {
                record_ws_message("accumulator", "in");
                let bytes: Vec<u8> = data.into();
                match assigner.route_event(Some(&tenant), &name, &bytes).await {
                    Ok(EventRoute::Sent { .. } | EventRoute::Held { .. }) => {}
                    other => {
                        warn!(accumulator = %name, result = ?other, "the frame was not sent to the accumulator; closing");
                        let _ = socket
                            .send(axum::extract::ws::Message::Close(Some(
                                axum::extract::ws::CloseFrame {
                                    code: 4404,
                                    reason: format!("accumulator '{}' not reachable", name).into(),
                                },
                            )))
                            .await;
                        break;
                    }
                }
            }
            Ok(axum::extract::ws::Message::Close(_)) | Err(_) => break,
            Ok(_) => {}
        }
    }
    debug!(accumulator = %name, "accumulator WebSocket closed (graph runner)");
}

/// How often the server pings a client whose frame waits for room.
const FULL_PING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

/// Sends one frame to the accumulator, and waits for room in its channel
/// (CLOACINA-T-1383). The server reads no other frame during the wait. This
/// slows the client down, and no event goes away.
///
/// A handler that does not read does not see that the client left. So it pings
/// the client during the wait. `None` when the client left: then the
/// accumulator does not get the frame.
async fn forward_frame(
    socket: &mut axum::extract::ws::WebSocket,
    registry: &EndpointRegistry,
    name: &str,
    scope: EndpointScope<'_>,
    bytes: Vec<u8>,
) -> Option<Result<usize, cloacina::reactor::endpoints::EndpointRegistryError>> {
    let mut send = std::pin::pin!(registry.send_to_accumulator_waiting(name, scope, bytes));
    loop {
        match tokio::time::timeout(FULL_PING_INTERVAL, &mut send).await {
            Ok(sent) => return Some(sent),
            Err(_) => {
                debug!(accumulator = %name, "the accumulator is full, a frame waits for room");
                let ping = axum::extract::ws::Message::Ping(Default::default());
                if socket.send(ping).await.is_err() {
                    return None;
                }
            }
        }
    }
}

/// Handles an accepted accumulator WebSocket connection.
///
/// Reads the messages and sends them through the EndpointRegistry to all
/// accumulators registered under this name. External clients send JSON. The
/// receiver of the accumulator socket deserializes it.
// Cognitive complexity 68 (limit 25), 12 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn handle_accumulator_socket(
    mut socket: axum::extract::ws::WebSocket,
    name: String,
    auth: AuthenticatedKey,
    registry: EndpointRegistry,
    dal: cloacina::dal::unified::DAL,
    // Decided at handshake: this accumulator's reactor is owned elsewhere and
    // no redirect was possible (no address published). Frames route through
    // the inject fallback rather than the direct registry send.
    known_foreign: Option<ForeignReactor>,
) {
    debug!(accumulator = %name, key = %auth.name, "accumulator WebSocket connected");
    let _conn_guard = WsConnectionGuard::new("accumulator");

    while let Some(msg) = socket.recv().await {
        match msg {
            Ok(axum::extract::ws::Message::Binary(data)) => {
                record_ws_message("accumulator", "in");
                // Forward raw bytes to accumulator — it deserializes JSON internally.
                let bytes: Vec<u8> = data.into();
                // CLOACINA-T-0921: `{name}` from the URL is resolved inside the
                // AUTHENTICATED key's tenant, so two tenants may both own an
                // accumulator called `ticks` without cross-wiring.
                let scope = EndpointScope {
                    tenant_id: auth.tenant_id.as_deref(),
                    is_admin: auth.is_admin,
                };
                // CLOACINA-T-0851: a connection accepted for a KNOWN-FOREIGN
                // accumulator (mid-takeover — no owner address existed at
                // handshake, so no redirect was possible) routes through
                // `inject_event`: local first (covers a takeover TO this
                // replica), then the durable outbox — slow but never lost.
                // Decided ONCE at handshake, not per frame, so the ordinary
                // local path below pays nothing for this. If ownership is
                // lost MID-connection instead, the local send fails, the
                // 4404 close fires, and the client's reconnect handshake
                // performs the redirect — which is the correct recovery.
                if let Some(foreign) = &known_foreign {
                    match cloacina::reactor::routing::inject_event(
                        &registry,
                        Some(&dal),
                        &name,
                        foreign.tenant_id.as_deref(),
                        bytes,
                    )
                    .await
                    {
                        Ok(_) => {
                            record_ws_message("accumulator", "in");
                            continue;
                        }
                        Err(e) => {
                            warn!(accumulator = %name, error = %e, "foreign-frame forward failed; closing");
                        }
                    }
                    let _ = socket
                        .send(axum::extract::ws::Message::Close(Some(
                            axum::extract::ws::CloseFrame {
                                code: 4404,
                                reason: format!("accumulator '{}' not reachable", name).into(),
                            },
                        )))
                        .await;
                    break;
                }
                match forward_frame(&mut socket, &registry, &name, scope, bytes).await {
                    None => {
                        debug!(accumulator = %name, "the client is gone, its frame waited for room");
                        break;
                    }
                    Some(Ok(count)) => {
                        debug!(accumulator = %name, recipients = count, "forwarded binary message");
                    }
                    Some(Err(e)) => {
                        warn!(accumulator = %name, error = %e, "failed to forward message");
                        if socket
                            .send(axum::extract::ws::Message::Close(Some(
                                axum::extract::ws::CloseFrame {
                                    code: 4404,
                                    reason: format!("accumulator '{}' not registered", name).into(),
                                },
                            )))
                            .await
                            .is_ok()
                        {
                            record_ws_message("accumulator", "out");
                        }
                        break;
                    }
                }
            }
            Ok(axum::extract::ws::Message::Text(_)) => {
                record_ws_message("accumulator", "in");
                warn!(accumulator = %name, "text frames not supported — send JSON as binary frame");
            }
            Ok(axum::extract::ws::Message::Close(_)) => {
                record_ws_message("accumulator", "in");
                debug!(accumulator = %name, "client sent close frame");
                break;
            }
            Ok(_) => {} // ping/pong handled by axum
            Err(e) => {
                warn!(accumulator = %name, error = %e, "WebSocket error");
                break;
            }
        }
    }

    debug!(accumulator = %name, "accumulator WebSocket disconnected");
}

/// Handles an accepted reactor WebSocket connection.
///
/// Receives JSON `ReactorCommand` messages. Sends ForceFire and FireWith to the
/// reactor through the EndpointRegistry. Sends GetState, Pause and Resume
/// through the ReactorHandle. Sends back `ReactorResponse` JSON.
// Cognitive complexity 44 (limit 25), 16 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn handle_reactor_socket(
    mut socket: axum::extract::ws::WebSocket,
    name: String,
    auth: AuthenticatedKey,
    registry: EndpointRegistry,
    state: AppState,
) {
    debug!(reactor = %name, key = %auth.name, "reactor WebSocket connected");
    let _conn_guard = WsConnectionGuard::new("reactor");

    // Get the reactor handle for GetState/Pause/Resume. CLOACINA-T-0921: resolved
    // within the authenticated key's tenant.
    let scope = EndpointScope {
        tenant_id: auth.tenant_id.as_deref(),
        is_admin: auth.is_admin,
    };
    let handle = registry.get_reactor_handle(&name, scope).await;

    while let Some(msg) = socket.recv().await {
        match msg {
            Ok(axum::extract::ws::Message::Text(text)) => {
                record_ws_message("reactor", "in");
                let response = match serde_json::from_str::<ReactorCommand>(&text) {
                    Ok(cmd) => {
                        // CLOACINA-T-1055: a command that changes state goes
                        // through the same matcher as a REST route, and writes
                        // the same audit row. Reading the state needs only the
                        // permission of the connect.
                        let action = command_action(&cmd);
                        let permitted = action.is_none()
                            || authorize_caller(&auth, Permission::ReactorsOperate).is_permit();
                        if let Some(action) = action
                            && !permitted
                        {
                            audit_record::record(
                                &state,
                                &auth,
                                auth.tenant_id.as_deref(),
                                AuditEvent::denied(
                                    action,
                                    Some(name.clone()),
                                    serde_json::json!({ "reason": DENY_ROLE, "via": "websocket" }),
                                ),
                            )
                            .await;
                            ReactorResponse::Error {
                                message: format!(
                                    "insufficient permissions: this command needs {}",
                                    Permission::ReactorsOperate.name()
                                ),
                            }
                        } else {
                            let response = match crate::reactor_assigner::current() {
                                Some(assigner) => {
                                    runner_reactor_command(&assigner, &auth, &name, cmd).await
                                }
                                None => {
                                    process_reactor_command(
                                        &name,
                                        cmd,
                                        &registry,
                                        &handle,
                                        auth.key_id,
                                        auth.tenant_id.clone(),
                                        auth.is_admin,
                                    )
                                    .await
                                }
                            };
                            if let Some(action) = action
                                && !matches!(response, ReactorResponse::Error { .. })
                            {
                                audit_record::record(
                                    &state,
                                    &auth,
                                    auth.tenant_id.as_deref(),
                                    AuditEvent::ok(action, name.as_str())
                                        .detail(serde_json::json!({ "via": "websocket" })),
                                )
                                .await;
                            }
                            response
                        }
                    }
                    Err(e) => ReactorResponse::Error {
                        message: format!("invalid command: {}", e),
                    },
                };

                let json = serde_json::to_string(&response).unwrap_or_else(|e| {
                    format!(
                        "{{\"type\":\"error\",\"message\":\"serialization failed: {}\"}}",
                        e
                    )
                });
                if socket
                    .send(axum::extract::ws::Message::Text(json.into()))
                    .await
                    .is_err()
                {
                    break;
                }
                record_ws_message("reactor", "out");
            }
            Ok(axum::extract::ws::Message::Close(_)) => {
                record_ws_message("reactor", "in");
                debug!(reactor = %name, "client sent close frame");
                break;
            }
            Ok(_) => {}
            Err(e) => {
                warn!(reactor = %name, error = %e, "WebSocket error");
                break;
            }
        }
    }

    debug!(reactor = %name, "reactor WebSocket disconnected");
}

/// The audited action of a reactor command, or `None` for a command that only
/// reads. A command with an action needs the permission `reactors.operate`.
fn command_action(cmd: &ReactorCommand) -> Option<audit_record::Action> {
    use audit_record::actions;
    match cmd {
        ReactorCommand::ForceFire | ReactorCommand::FireWith { .. } => Some(actions::REACTOR_FIRE),
        ReactorCommand::Pause => Some(actions::REACTOR_PAUSE),
        ReactorCommand::Resume => Some(actions::REACTOR_RESUME),
        ReactorCommand::GetState => None,
    }
}

/// One command of the reactor socket, for a reactor that runs on an agent
/// (CLOACINA-T-1321). The state is the last state that the owner reported. A
/// fire, a pause or a resume becomes an outbox row for the owner agent. The
/// answer says that the server sent the command, not that the reactor did it.
async fn runner_reactor_command(
    assigner: &crate::reactor_assigner::ReactorAssigner,
    auth: &AuthenticatedKey,
    name: &str,
    cmd: ReactorCommand,
) -> ReactorResponse {
    let reactor = match crate::routes::health_graphs::runner_reactor(assigner, auth, name).await {
        Ok(reactor) => reactor,
        Err(e) => {
            return ReactorResponse::Error {
                message: e.message.clone(),
            };
        }
    };
    if matches!(cmd, ReactorCommand::GetState) {
        return ReactorResponse::State {
            cache: reactor
                .report
                .and_then(|mut r| r.state.remove(name))
                .unwrap_or_default(),
        };
    }
    let answer = match &cmd {
        ReactorCommand::Pause => ReactorResponse::Paused,
        ReactorCommand::Resume => ReactorResponse::Resumed,
        _ => ReactorResponse::Fired,
    };
    match assigner.send_command(&reactor.row, &cmd).await {
        Ok(_) => answer,
        Err(message) => ReactorResponse::Error { message },
    }
}

/// Maps a ReactorCommand to its ReactorOp, for the authorization checks.
fn command_to_op(cmd: &ReactorCommand) -> cloacina::reactor::endpoints::ReactorOp {
    use cloacina::reactor::endpoints::ReactorOp;
    match cmd {
        ReactorCommand::ForceFire => ReactorOp::ForceFire,
        ReactorCommand::FireWith { .. } => ReactorOp::FireWith,
        ReactorCommand::GetState => ReactorOp::GetState,
        ReactorCommand::Pause => ReactorOp::Pause,
        ReactorCommand::Resume => ReactorOp::Resume,
    }
}

/// Runs one reactor command and returns the answer.
async fn process_reactor_command(
    name: &str,
    cmd: ReactorCommand,
    registry: &EndpointRegistry,
    handle: &Option<cloacina::reactor::runtime::ReactorHandle>,
    key_id: uuid::Uuid,
    key_tenant_id: Option<String>,
    key_is_admin: bool,
) -> ReactorResponse {
    // Per-command authZ check
    let op = command_to_op(&cmd);
    let ctx = KeyContext {
        key_id: &key_id,
        tenant_id: key_tenant_id.as_deref(),
        is_admin: key_is_admin,
    };
    if let Err(_e) = registry.check_reactor_op_auth(name, &ctx, &op).await {
        return ReactorResponse::Error {
            message: format!("operation {:?} not permitted on reactor '{}'", op, name),
        };
    }

    // CLOACINA-T-0921: commands resolve the reactor inside the caller's tenant.
    let scope = EndpointScope::from_key_context(&ctx);

    match cmd {
        ReactorCommand::ForceFire => {
            match registry
                .send_to_reactor(name, scope, ManualCommand::ForceFire)
                .await
            {
                Ok(()) => ReactorResponse::Fired,
                Err(e) => ReactorResponse::Error {
                    message: e.to_string(),
                },
            }
        }
        ReactorCommand::FireWith { cache } => {
            let mut input_cache = InputCache::new();
            for (k, v) in cache {
                input_cache.update(SourceName::new(&k), v);
            }
            match registry
                .send_to_reactor(name, scope, ManualCommand::FireWith(input_cache))
                .await
            {
                Ok(()) => ReactorResponse::Fired,
                Err(e) => ReactorResponse::Error {
                    message: e.to_string(),
                },
            }
        }
        ReactorCommand::GetState => match handle {
            Some(h) => {
                let state = h.get_state().await;
                ReactorResponse::State { cache: state }
            }
            None => ReactorResponse::Error {
                message: format!("no reactor handle for '{}'", name),
            },
        },
        ReactorCommand::Pause => match handle {
            Some(h) => {
                h.pause();
                ReactorResponse::Paused
            }
            None => ReactorResponse::Error {
                message: format!("no reactor handle for '{}'", name),
            },
        },
        ReactorCommand::Resume => match handle {
            Some(h) => {
                h.resume();
                ReactorResponse::Resumed
            }
            None => ReactorResponse::Error {
                message: format!("no reactor handle for '{}'", name),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The handshake redirect names the route that the router serves
    /// (`/v1/ws/accumulator/{name}`, singular).
    #[test]
    fn the_accumulator_redirect_names_the_registered_route() {
        let location = accumulator_ws_location("http://replica-2:8080/", "orders");
        assert_eq!(location, "http://replica-2:8080/v1/ws/accumulator/orders");
        let table = crate::routes::authz::build_authz_table();
        let route = location
            .strip_prefix("http://replica-2:8080")
            .unwrap()
            .replace("orders", "{name}");
        assert!(
            table.get(&axum::http::Method::GET, &route).is_some(),
            "{route} is not a route of the server"
        );
    }

    #[test]
    fn a_reactor_command_that_changes_state_has_an_audit_action() {
        use crate::routes::audit::actions;
        assert_eq!(
            command_action(&ReactorCommand::ForceFire),
            Some(actions::REACTOR_FIRE)
        );
        assert_eq!(
            command_action(&ReactorCommand::FireWith {
                cache: Default::default()
            }),
            Some(actions::REACTOR_FIRE)
        );
        assert_eq!(
            command_action(&ReactorCommand::Pause),
            Some(actions::REACTOR_PAUSE)
        );
        assert_eq!(
            command_action(&ReactorCommand::Resume),
            Some(actions::REACTOR_RESUME)
        );
        assert_eq!(command_action(&ReactorCommand::GetState), None);
    }
}
