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

//! The substrate delivery WebSocket endpoint
//! (COLLIERY-I-0114 / spec CLOACINA-D-0012 / ADR CLOACINA-A-0006, task CLOACINA-T-0627).
//!
//! `GET /v1/ws/delivery/{recipient}`: a recipient connects here. It gets
//! [`cloacina::delivery::ServerMessage`] frames and acks them.
//!
//! The `guard` middleware authenticates the upgrade request. The request
//! carries an `Authorization: Bearer …` header, or a single-use `?token=…`
//! ticket from `POST /auth/ws-ticket`. The middleware also checks the
//! permission that the kind of recipient needs. `agent:` needs `agent.act`,
//! `exec_events:` needs `executions.read`, and `ops_metrics:` needs
//! `ops.read`. The `tenant_id` of the authenticated key sets the tenant. A
//! recipient gets only the rows whose `delivery_outbox.tenant_id` matches its
//! auth context.
//!
//! [`cloacina::security::ownership`] decides who can open which recipient,
//! and which rows a connection can ack (CLOACINA-T-1051, CLOACINA-T-1052).
//! Only the key that registered the agent can open `agent:<id>`. An ack
//! applies only to a row for the connection's own recipient and tenant.
//!
//! Reconnect model: on accept, the handler sets each `delivered` row of
//! `(recipient, tenant)` back to `pending` and wakes the relay. The relay
//! then pushes those rows again through the normal sink path. There is no
//! separate resync frame. A recipient sees `welcome`, then `push` messages.
//! It must be idempotent on the row id (NFR-1.1.2).

use axum::Extension;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Path, State, WebSocketUpgrade};
use axum::response::Response;
use cloacina::dal::DAL;
use cloacina::delivery::{ClientMessage, DELIVERY_PROTOCOL_VERSION, ServerMessage, WakeHandle};
use cloacina::security::ownership::{DeliveryScope, RecipientKind};
use tracing::{debug, info, warn};

use crate::AppState;
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use cloacina_service_dal::ServiceDal;

/// `GET /v1/ws/delivery/{recipient}`: the substrate delivery subscription.
///
/// # Errors
///
/// Returns `ApiError` 403 when the key may not open `recipient`, or when the key
/// has no tenant and is not an admin key. Returns 500 when the roster lookup
/// fails, or when the tenant database of an agent connection does not open.
#[utoipa::path(
    get,
    path = "/v1/ws/delivery/{recipient}",
    summary = "Open a delivery stream",
    description = "Upgrades to a WebSocket that delivers the messages of one recipient: work for an agent (`agent:<id>`), the events of an execution (`exec_events:<id>`) or operations metrics (`ops_metrics:<scope>`). The kind of recipient decides the permission the key needs. Send the key as a bearer header, or a ticket in `?token=`. The frames are in the WebSocket Protocol reference.",
    tag = "websockets",
    params(
        ("recipient" = String, Path, description = "The recipient: `agent:<agent_id>`, `exec_events:<execution_id>` or `ops_metrics:<scope>`"),
        ("token" = Option<String>, Query, description = "A single-use ticket from `POST /v1/auth/ws-ticket`, for a client that cannot set the `Authorization` header"),
    ),
    responses(
        (status = 101, description = "Switched to the WebSocket protocol. The server sends `welcome`, then `push` frames; the client acks each push"),
        (status = 400, description = "Not a WebSocket upgrade request (plain text from the web framework, not the error envelope)"),
        (status = 401, description = "No bearer key and no ticket, or the key or the ticket is not valid. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key may not open this recipient, or has no tenant and is not a platform admin key. Codes: `insufficient_permissions`, `recipient_access_denied`, `tenant_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn delivery_ws(
    Path(recipient): Path<String>,
    State(state): State<AppState>,
    // CLOACINA-T-1055: the `guard` middleware authenticated the upgrade
    // request (bearer key or single-use ticket) and checked the permission
    // that this kind of recipient asks for.
    Extension(auth): Extension<AuthenticatedKey>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    require_recipient(&state, &auth, &recipient).await?;
    let tenant = connection_tenant(&auth)?;
    info!(
        recipient = %recipient,
        key = %auth.name,
        tenant = ?auth.tenant_id,
        "delivery WebSocket upgrade accepted"
    );
    let dal = DAL::new(state.database.clone());
    let sink = state.delivery_sink.clone();
    let wake = state.delivery_wake.clone();
    // CLOACINA-T-1319, CLOACINA-T-1379: an agent's connection also takes
    // the checkpoints of the reactors it runs. A checkpoint and its firings
    // are tenant data: they go to the tenant's own schema, through the
    // tenant's pool. An agent's connection does not open without that pool:
    // a checkpoint is never written to another schema.
    let tenant_dal = match &tenant {
        Some(tenant) if recipient.starts_with(cloacina_fleet_protocol::AGENT_RECIPIENT_PREFIX) => {
            Some(
                state
                    .tenant_databases
                    .resolve(tenant, &state.database)
                    .await
                    .map(DAL::new)
                    .map_err(|e| {
                        ApiError::internal_logged("the tenant's database did not open", &e)
                    })?,
            )
        }
        _ => None,
    };
    Ok(ws.on_upgrade(move |socket| {
        handle_delivery_socket(socket, recipient, tenant, dal, tenant_dal, sink, wake)
    }))
}

/// Refuses the upgrade unless the key can open `recipient` (CLOACINA-T-1051;
/// the rule is [`cloacina::security::ownership::Principal::may_subscribe`]).
/// For `agent:<id>`, the roster row of the agent names the holder.
pub(crate) async fn require_recipient(
    state: &AppState,
    auth: &AuthenticatedKey,
    recipient: &str,
) -> Result<(), ApiError> {
    let agent_row = match RecipientKind::of(recipient) {
        RecipientKind::Agent(agent_id) => state
            .agent_registry
            .agent_owner(agent_id)
            .await
            .map_err(|e| ApiError::internal_logged("agent roster lookup failed", &e))?,
        _ => None,
    };
    let principal = crate::routes::agent::principal_of(auth);
    if let Err(why) = principal.may_subscribe(recipient, agent_row.as_ref()) {
        metrics::counter!("cloacina_delivery_refused_subscriptions_total", "reason" => why.as_str())
            .increment(1);
        warn!(
            recipient = %recipient,
            key = %auth.name,
            tenant = ?auth.tenant_id,
            reason = %why,
            "delivery WebSocket refused: the key may not open this recipient"
        );
        return Err(ApiError::forbidden(
            "recipient_access_denied",
            "this key may not open this delivery recipient",
        ));
    }
    Ok(())
}

/// The tenant of a delivery connection (CLOACINA-T-1053).
///
/// The sink matches `(recipient, tenant)` exactly. A connection with no
/// tenant is the admin view. It gets the rows with no tenant and the
/// all-tenant snapshot of `ops_metrics:global`. Thus "no tenant" on the
/// connection must mean "admin", never only "the key has no tenant":
///
/// - a key with a tenant: that tenant;
/// - an admin key with no tenant: no tenant, the admin view;
/// - a key with no tenant that is not an admin (an OIDC `_` rule): refused.
fn connection_tenant(auth: &AuthenticatedKey) -> Result<Option<String>, ApiError> {
    match (&auth.tenant_id, auth.is_admin) {
        (Some(tenant), _) => Ok(Some(tenant.clone())),
        (None, true) => Ok(None),
        (None, false) => Err(ApiError::forbidden(
            "tenant_access_denied",
            "key has no tenant",
        )),
    }
}

/// The state machine of one connection.
// Cognitive complexity 79 (limit 25), 23 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn handle_delivery_socket(
    mut socket: WebSocket,
    recipient: String,
    tenant: Option<String>,
    dal: DAL,
    tenant_dal: Option<DAL>,
    sink: std::sync::Arc<crate::delivery_sink::WsDeliverySink>,
    wake: WakeHandle,
) {
    debug!(recipient = %recipient, tenant = ?tenant, "delivery WS connected");
    // What this connection may ack: the rows of its own recipient and tenant.
    let scope = DeliveryScope::new(recipient.clone(), tenant.clone());

    // Register first so any NOTIFY-driven wake during catch-up lands somewhere.
    let (conn_id, mut rx) = sink.register(&recipient, tenant.as_deref());

    // Reset the stuck-`delivered` set for (recipient, tenant) → `pending`, so
    // the relay re-pushes them via the normal sink path on the next drain.
    // (Race-free: rows that were never delivered are already `pending`; rows
    // that the relay marks `delivered` AFTER this reset will be the new live
    // pushes, which is what we want.)
    match dal
        .delivery_outbox()
        .reset_delivered_to_pending_for_recipient(&recipient, tenant.as_deref())
        .await
    {
        Ok(n) if n > 0 => debug!(
            recipient = %recipient, count = n,
            "reset stuck-delivered rows for reconnect resync"
        ),
        Ok(_) => {}
        Err(e) => warn!(error = %e, "reset_delivered_to_pending failed; continuing"),
    }

    // Kick the relay so the just-reset rows (and anything else pending) drain.
    wake.wake();

    // Welcome frame.
    let welcome = ServerMessage::Welcome {
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        // For v1 we omit the actual max id; the field is advisory and consumers
        // don't yet use it. Future: query a max(id) for this recipient/tenant.
        max_known_id: 0,
    };
    if !send_server_frame(&mut socket, &welcome).await {
        sink.unregister(&recipient, tenant.as_deref(), conn_id);
        return;
    }

    // Main loop: pump pushes from the relay-fed channel, accept acks from the
    // socket, exit cleanly on disconnect or fatal error.
    loop {
        tokio::select! {
            push = rx.recv() => match push {
                Some(frame) => {
                    // CLOACINA-T-1319: a start of a reactor goes out with
                    // the checkpoint stored at this moment; a start of an
                    // owner that lost the reactor does not go out.
                    let Some(frame) = fresh_reactor_start(frame, &dal, tenant_dal.as_ref(), &scope).await
                    else {
                        continue;
                    };
                    // CLOACINA-T-1320: an event of a reactor goes only to
                    // the reactor's owner.
                    let Some(frame) = owned_reactor_event(frame, &dal, &scope, &wake).await else {
                        continue;
                    };
                    if !send_server_frame(&mut socket, &frame).await {
                        break;
                    }
                }
                None => {
                    // Sink dropped our sender — either another connection took
                    // over for this (recipient, tenant) or the sink was torn
                    // down. Either way we're done.
                    debug!(recipient = %recipient, "sink sender closed");
                    break;
                }
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    // CLOACINA-T-1319: a reactor checkpoint is answered on
                    // this socket.
                    if let Some(answer) =
                        reactor_checkpoint_frame(&text, &dal, tenant_dal.as_ref(), &scope).await
                    {
                        if !send_server_frame(&mut socket, &answer).await {
                            break;
                        }
                        continue;
                    }
                    if let FrameOutcome::Close { code, reason } =
                        handle_client_frame(&text, &dal, &scope).await
                    {
                        let _ = socket.send(Message::Close(Some(axum::extract::ws::CloseFrame {
                            code,
                            reason: reason.into(),
                        }))).await;
                        break;
                    }
                }
                Some(Ok(Message::Binary(_))) => {
                    warn!(recipient = %recipient, "substrate WS expects JSON text frames, got binary");
                }
                Some(Ok(Message::Close(_))) | None => {
                    debug!(recipient = %recipient, "client closed connection");
                    break;
                }
                Some(Ok(_)) => {} // ping/pong handled by axum
                Some(Err(e)) => {
                    warn!(recipient = %recipient, error = %e, "WS recv error");
                    break;
                }
            }
        }
    }

    sink.unregister(&recipient, tenant.as_deref(), conn_id);
    debug!(recipient = %recipient, "delivery WS disconnected");
}

/// Serializes a `ServerMessage` and sends it as a text frame. Returns `false`
/// when the send fails. The caller then leaves the loop.
async fn send_server_frame(socket: &mut WebSocket, msg: &ServerMessage) -> bool {
    match serde_json::to_string(msg) {
        Ok(json) => match socket.send(Message::Text(json.into())).await {
            Ok(()) => true,
            Err(e) => {
                warn!(error = %e, "delivery WS send failed");
                false
            }
        },
        Err(e) => {
            warn!(error = %e, "failed to serialize ServerMessage; closing");
            false
        }
    }
}

/// The result of one client frame: continue, or close with a specific code
/// and reason.
enum FrameOutcome {
    Ok,
    Close { code: u16, reason: &'static str },
}

/// What an ack from a client did ([`apply_client_ack`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AckOutcome {
    /// The ack applies to the row.
    Applied,
    /// The row has its ack already, or no row has the id. Nothing changed.
    Noop,
    /// The row is for another recipient or tenant. Nothing changed.
    Refused,
}

/// Applies an ack that a client sent on a connection with `scope`
/// (CLOACINA-T-1052). The ack applies only to a row for the connection's own
/// recipient and tenant: the update holds the filter. An ack for a row out of
/// the scope changes nothing. The function logs it and counts it in
/// `cloacina_delivery_refused_acks_total`.
pub(crate) async fn apply_client_ack(
    dal: &DAL,
    scope: &DeliveryScope,
    id: i64,
) -> Result<AckOutcome, cloacina::error::ValidationError> {
    let outbox = dal.delivery_outbox();
    if outbox
        .mark_acked_for(id, &scope.recipient, scope.tenant_id.as_deref())
        .await?
    {
        return Ok(AckOutcome::Applied);
    }
    // Not applied: tell a repeated ack from an ack of somebody else's row.
    match outbox.get(id).await? {
        Some(row) if !scope.owns_row(&row.recipient, row.tenant_id.as_deref()) => {
            metrics::counter!("cloacina_delivery_refused_acks_total").increment(1);
            warn!(
                id,
                recipient = %scope.recipient,
                tenant = ?scope.tenant_id,
                "delivery WS: ack refused: the row is not addressed to this connection; \
                 nothing changed"
            );
            Ok(AckOutcome::Refused)
        }
        _ => Ok(AckOutcome::Noop),
    }
}

/// The agent of a connection, and its tenant as the reactor assignments name
/// it (`""`: none). `None`: the recipient is not an agent.
fn agent_of(scope: &DeliveryScope) -> Option<(&str, &str)> {
    let agent_id = scope
        .recipient
        .strip_prefix(cloacina_fleet_protocol::AGENT_RECIPIENT_PREFIX)?;
    Some((agent_id, scope.tenant_id.as_deref().unwrap_or("")))
}

/// The location of the checkpoints of the connection's reactors
/// (CLOACINA-T-1379): the DAL of the connection's tenant, on the tenant's
/// pool. A connection with no tenant uses the server's own DAL. `None`: the
/// connection has a tenant, and its pool is not open here. Then nothing reads
/// or writes a checkpoint.
fn checkpoint_store<'a>(
    dal: &'a DAL,
    tenant_dal: Option<&'a DAL>,
    scope: &DeliveryScope,
) -> Option<&'a DAL> {
    match (tenant_dal, &scope.tenant_id) {
        (Some(tenant_dal), _) => Some(tenant_dal),
        (None, None) => Some(dal),
        (None, Some(_)) => None,
    }
}

/// A `push` of a reactor start, with the checkpoint that the server holds for
/// the reactor now (CLOACINA-T-1319). Each other frame comes back unchanged.
/// `None`: the start is for an agent that no longer owns the reactor at the
/// epoch of the start. The function closes its row and sends nothing.
///
/// The owner and the epoch come from the global row. The checkpoint comes from
/// the tenant's schema (CLOACINA-T-1379). That read raises the epoch of the
/// checkpoint row to the epoch of the start. After it, the server refuses a
/// checkpoint of an earlier owner.
async fn fresh_reactor_start(
    frame: ServerMessage,
    dal: &DAL,
    tenant_dal: Option<&DAL>,
    scope: &DeliveryScope,
) -> Option<ServerMessage> {
    use base64::Engine as _;
    let ServerMessage::Push {
        id,
        kind,
        recipient,
        tenant_id,
        ..
    } = &frame
    else {
        return Some(frame);
    };
    if kind != cloacina::fleet::REACTOR_PACKET_KIND {
        return Some(frame);
    }
    let Some((agent_id, tenant)) = agent_of(scope) else {
        return Some(frame);
    };
    let Ok(mut packet) = frame
        .decode_push_payload()
        .map_err(|e| e.to_string())
        .and_then(|bytes| {
            serde_json::from_slice::<cloacina::fleet::ReactorStartPacket>(&bytes)
                .map_err(|e| e.to_string())
        })
    else {
        // The agent reports a packet it cannot decode.
        return Some(frame);
    };
    let stored = match dal
        .reactor_assignments()
        .is_owner(tenant, &packet.reactor_name, agent_id, packet.epoch)
        .await
    {
        Ok(false) => Ok(None),
        Err(e) => Err(e),
        Ok(true) => match checkpoint_store(dal, tenant_dal, scope) {
            Some(store) => {
                store
                    .reactor_checkpoints()
                    .start_from(tenant, &packet.reactor_name, packet.epoch)
                    .await
            }
            None => Err(cloacina::error::ValidationError::ConnectionPool(
                "the tenant's database is not open on this connection".to_string(),
            )),
        },
    };
    match stored {
        Ok(Some(checkpoint)) => {
            packet.checkpoint =
                checkpoint.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes));
            match serde_json::to_vec(&packet) {
                Ok(payload) => Some(ServerMessage::push(
                    *id,
                    kind.clone(),
                    recipient.clone(),
                    tenant_id.clone(),
                    &payload,
                )),
                Err(_) => Some(frame),
            }
        }
        Ok(None) => {
            info!(
                id,
                reactor = %packet.reactor_name,
                epoch = packet.epoch,
                agent_id,
                "delivery WS: a start of a reactor the agent no longer owns is closed, not sent"
            );
            let _ = dal.delivery_outbox().mark_acked(*id).await;
            None
        }
        Err(e) => {
            // Not sent now; the row stays open and is pushed again.
            warn!(id, error = %e, "delivery WS: the reactor's checkpoint could not be read");
            None
        }
    }
}

/// A `push` of an event for a reactor, when the agent of this connection owns
/// the reactor (CLOACINA-T-1320). Each other frame comes back unchanged.
///
/// `None`: the agent is not the owner. The reactor moved while the event was
/// on its way, or the sweep moved the rows of a dead agent here. The function
/// then sends the row to the owner, or holds it when there is no owner. It
/// sends nothing on this connection. It closes the event of a reactor that no
/// longer has a row.
async fn owned_reactor_event(
    frame: ServerMessage,
    dal: &DAL,
    scope: &DeliveryScope,
    wake: &WakeHandle,
) -> Option<ServerMessage> {
    let ServerMessage::Push { id, kind, .. } = &frame else {
        return Some(frame);
    };
    let Some(reactor) = kind
        .strip_prefix(cloacina::fleet::REACTOR_EVENT_KIND_PREFIX)
        .or_else(|| kind.strip_prefix(cloacina::fleet::REACTOR_COMMAND_KIND_PREFIX))
    else {
        return Some(frame);
    };
    let Some((agent_id, tenant)) = agent_of(scope) else {
        return Some(frame);
    };
    match dal.reactor_assignments().get(tenant, reactor).await {
        Ok(Some(row)) if row.agent_id.as_deref() == Some(agent_id) => Some(frame),
        Ok(Some(row)) => {
            let to = match &row.agent_id {
                Some(owner) => {
                    format!("{}{owner}", cloacina_fleet_protocol::AGENT_RECIPIENT_PREFIX)
                }
                None => cloacina::fleet::reactor_hold_recipient(reactor),
            };
            debug!(id, reactor, agent_id, to = %to, "delivery WS: an event of a reactor this agent does not own is addressed again");
            let _ = dal.delivery_outbox().readdress_open_row(*id, &to).await;
            wake.wake();
            None
        }
        Ok(None) => {
            let _ = dal.delivery_outbox().mark_acked(*id).await;
            None
        }
        Err(e) => {
            // Not sent now; the row stays open and is pushed again.
            warn!(id, error = %e, "delivery WS: the reactor's owner could not be read");
            None
        }
    }
}

/// Takes a reactor checkpoint that an agent sent on its connection
/// (CLOACINA-T-1319), and gives the answer to send back. `None`: the frame is
/// not a reactor checkpoint.
///
/// The server stores the checkpoint only when the agent of the connection
/// owns the reactor at the epoch of the frame. There are two compares
/// (CLOACINA-T-1379). The first compares the owner and the epoch of the global
/// row. The second compares the epoch of the checkpoint row in the tenant's
/// schema, in the statement that writes it. The second compare holds across a
/// takeover between the two: see [`cloacina_service_dal::reactor_checkpoints`].
///
/// The checkpoint goes through the tenant's pool. The server then writes the
/// firings of a stored checkpoint for the tenant's subscribed workflows, in the
/// same schema. On an error, the answer says that the server stored nothing
/// (version 0). The agent then sends the checkpoint again.
// Cognitive complexity 51 (limit 25), 9 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn reactor_checkpoint_frame(
    text: &str,
    dal: &DAL,
    tenant_dal: Option<&DAL>,
    scope: &DeliveryScope,
) -> Option<ServerMessage> {
    use base64::Engine as _;
    // A cheap test first: the acks are many, the checkpoints few.
    if !text.contains("\"reactor_checkpoint\"") {
        return None;
    }
    let Ok(ClientMessage::ReactorCheckpoint {
        reactor_name,
        epoch,
        version,
        state,
        firings,
        ..
    }) = serde_json::from_str::<ClientMessage>(text)
    else {
        return None;
    };
    let refused = ServerMessage::ReactorCheckpointRefused {
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        reactor_name: reactor_name.clone(),
        epoch,
    };
    let Some((agent_id, tenant)) = agent_of(scope) else {
        warn!(recipient = %scope.recipient, "delivery WS: a reactor checkpoint from a recipient that is not an agent");
        return Some(refused);
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&state) else {
        warn!(agent_id, reactor = %reactor_name, "delivery WS: a reactor checkpoint whose state is not base64");
        return Some(refused);
    };
    let stored = match dal
        .reactor_assignments()
        .is_owner(tenant, &reactor_name, agent_id, epoch)
        .await
    {
        Ok(false) => Ok(false),
        Err(e) => Err(e),
        Ok(true) => match checkpoint_store(dal, tenant_dal, scope) {
            Some(store) => {
                store
                    .reactor_checkpoints()
                    .store(tenant, &reactor_name, epoch, version as i64, bytes)
                    .await
            }
            None => Err(cloacina::error::ValidationError::ConnectionPool(
                "the tenant's database is not open on this connection".to_string(),
            )),
        },
    };
    match stored {
        Ok(true) => {}
        Ok(false) => {
            info!(
                agent_id,
                reactor = %reactor_name,
                epoch,
                "delivery WS: a checkpoint of an agent that is not the owner at that epoch is refused"
            );
            return Some(refused);
        }
        Err(e) => {
            warn!(agent_id, reactor = %reactor_name, error = %e, "delivery WS: the checkpoint was not stored");
            return Some(ServerMessage::ReactorCheckpointStored {
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                reactor_name,
                epoch,
                // Not this version: the agent sends it again.
                version: 0,
            });
        }
    }
    if !firings.is_empty() {
        match tenant_dal {
            Some(tenant_dal) => {
                for firing in &firings {
                    let fired_at = chrono::DateTime::from_timestamp_millis(firing.fired_at_unix_ms)
                        .map(cloacina::database::universal_types::UniversalTimestamp)
                        .unwrap_or_else(
                            cloacina::database::universal_types::UniversalTimestamp::now,
                        );
                    if let Err(e) = tenant_dal
                        .reactor_subscriptions()
                        .insert_firing(&firing.reactor, tenant, firing.payload.clone(), fired_at)
                        .await
                    {
                        warn!(agent_id, reactor = %firing.reactor, error = %e, "delivery WS: a firing was not written");
                    }
                }
            }
            None => warn!(
                agent_id,
                reactor = %reactor_name,
                "delivery WS: the tenant's database is not open on this connection; {} firing(s) not written",
                firings.len()
            ),
        }
    }
    Some(ServerMessage::ReactorCheckpointStored {
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        reactor_name,
        epoch,
        version,
    })
}

/// Records the metrics that an agent sent for a reactor that it runs
/// (CLOACINA-T-1367). This occurs only when the agent of the connection owns
/// the reactor at `epoch`. For each other frame, the function records no
/// metrics and counts the frame.
async fn reactor_metrics_frame(
    dal: &DAL,
    scope: &DeliveryScope,
    reactor_name: &str,
    epoch: i64,
    metrics: &str,
) {
    let Some((agent_id, tenant)) = agent_of(scope) else {
        crate::reactor_metrics::refused("not_owner");
        return;
    };
    match dal.reactor_assignments().get(tenant, reactor_name).await {
        Ok(Some(row)) if row.agent_id.as_deref() == Some(agent_id) && row.epoch == epoch => {
            crate::reactor_metrics::record(tenant, metrics);
        }
        Ok(_) => {
            debug!(agent_id, reactor = %reactor_name, epoch, "delivery WS: metrics of an agent that is not the owner at that epoch are not recorded");
            crate::reactor_metrics::refused("not_owner");
        }
        Err(e) => {
            warn!(agent_id, reactor = %reactor_name, error = %e, "delivery WS: the reactor's owner could not be read; its metrics are not recorded");
            crate::reactor_metrics::refused("owner_not_read");
        }
    }
}

/// Parses one client frame and acts on it.
// Cognitive complexity 64 (limit 25), 8 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn handle_client_frame(text: &str, dal: &DAL, scope: &DeliveryScope) -> FrameOutcome {
    // Each inbound client frame, truncated, at debug: a reactor sends a
    // metrics frame every second or two.
    let preview: String = text.chars().take(256).collect();
    debug!(frame = %preview, "delivery WS: client frame received");
    let msg = match serde_json::from_str::<ClientMessage>(text) {
        Ok(m) => m,
        Err(e) => {
            warn!(error = %e, frame = %text, "delivery WS: invalid client frame");
            return FrameOutcome::Close {
                code: 4400,
                reason: "invalid client frame",
            };
        }
    };
    match msg {
        ClientMessage::Ack { id, .. } => {
            // Idempotent: an ack of a row that is acked already or does not
            // exist changes nothing. An ack of a row of another recipient or
            // tenant changes nothing either (CLOACINA-T-1052). The applied
            // ack is logged at info (CLOACINA-T-0629 contract diagnostic) so server
            // stderr shows ack flow at the default RUST_LOG=info level.
            match apply_client_ack(dal, scope, id).await {
                Ok(AckOutcome::Applied) => info!(id, "delivery WS: ack applied"),
                Ok(AckOutcome::Noop) => {
                    debug!(
                        id,
                        "delivery WS: ack of an acked or unknown row; nothing changed"
                    )
                }
                Ok(AckOutcome::Refused) => {}
                Err(e) => warn!(id, error = %e, "delivery WS: ack failed"),
            }
        }
        ClientMessage::Hello {
            protocol_version, ..
        } => {
            // CLOACINA-T-0644: the Hello handshake declares the client's protocol
            // version; reject versions this server doesn't speak so an old
            // server fails loudly against a newer SDK instead of silently
            // misinterpreting frames. (v1 still ignores the cursor — the
            // connect-time reset+wake covers replay.)
            if protocol_version != DELIVERY_PROTOCOL_VERSION {
                warn!(
                    got = protocol_version,
                    supported = DELIVERY_PROTOCOL_VERSION,
                    "delivery WS: unsupported protocol_version in hello"
                );
                return FrameOutcome::Close {
                    code: 4426,
                    reason: "unsupported protocol_version",
                };
            }
            debug!("delivery WS hello (cursor ignored in v1)");
        }
        // Taken by `reactor_checkpoint_frame` before this function.
        ClientMessage::ReactorCheckpoint { .. } => {}
        // CLOACINA-T-1321: the report of a reactor the agent runs. Kept
        // only when the agent is the owner at that epoch.
        ClientMessage::ReactorStatus {
            reactor_name,
            epoch,
            status,
            ..
        } => {
            if let Some((agent_id, tenant)) = agent_of(scope)
                && let Err(e) = dal
                    .reactor_assignments()
                    .store_status(tenant, &reactor_name, agent_id, epoch, &status)
                    .await
            {
                warn!(agent_id, reactor = %reactor_name, error = %e, "delivery WS: the reactor's report was not kept");
            }
        }
        // CLOACINA-T-1367: what the worker of a reactor recorded as
        // metrics. Recorded only when the agent is the owner at that epoch.
        ClientMessage::ReactorMetrics {
            reactor_name,
            epoch,
            metrics,
            ..
        } => reactor_metrics_frame(dal, scope, &reactor_name, epoch, &metrics).await,
    }
    FrameOutcome::Ok
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use cloacina::models::delivery_outbox::NewDeliveryOutbox;

    async fn outbox_db() -> DAL {
        let url = format!(
            "file:delivery_ws_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = cloacina::database::Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    async fn enqueue(dal: &DAL, recipient: &str, tenant: Option<&str>) -> i64 {
        dal.delivery_outbox()
            .enqueue(NewDeliveryOutbox {
                recipient: recipient.to_string(),
                kind: "work_packet".to_string(),
                tenant_id: tenant.map(str::to_string),
                payload: b"{}".to_vec(),
            })
            .await
            .unwrap()
            .id
    }

    async fn state_of(dal: &DAL, id: i64) -> String {
        dal.delivery_outbox()
            .get(id)
            .await
            .unwrap()
            .unwrap()
            .delivery_state
    }

    fn scope(recipient: &str, tenant: Option<&str>) -> DeliveryScope {
        DeliveryScope::new(recipient, tenant.map(str::to_string))
    }

    /// CLOACINA-T-1052, across tenants: a connection of tenant A sends an ack
    /// frame with the row id of a work packet of tenant B. The row stays.
    #[tokio::test]
    async fn an_ack_frame_for_a_row_of_another_tenant_changes_nothing() {
        let dal = outbox_db().await;
        let theirs = enqueue(&dal, "agent:b1", Some("tenant-b")).await;
        let mine = scope("agent:a1", Some("tenant-a"));

        let frame = format!(r#"{{"type":"ack","protocol_version":1,"id":{theirs}}}"#);
        assert!(matches!(
            handle_client_frame(&frame, &dal, &mine).await,
            FrameOutcome::Ok
        ));
        assert_eq!(state_of(&dal, theirs).await, "pending");
        assert_eq!(
            apply_client_ack(&dal, &mine, theirs).await.unwrap(),
            AckOutcome::Refused
        );
        // The same recipient name in another tenant is another scope.
        assert_eq!(
            apply_client_ack(&dal, &scope("agent:b1", Some("tenant-a")), theirs)
                .await
                .unwrap(),
            AckOutcome::Refused
        );
        // A connection with no tenant does not own the rows of a tenant.
        assert_eq!(
            apply_client_ack(&dal, &scope("agent:b1", None), theirs)
                .await
                .unwrap(),
            AckOutcome::Refused
        );
        assert_eq!(state_of(&dal, theirs).await, "pending");
    }

    /// CLOACINA-T-1052, in one tenant: a connection cannot ack a row of another
    /// recipient of its tenant. Such rows are the packet of another agent, the
    /// events of an execution, and an alert notice.
    #[tokio::test]
    async fn an_ack_for_a_row_of_another_recipient_of_the_tenant_changes_nothing() {
        let dal = outbox_db().await;
        let other_agent = enqueue(&dal, "agent:a2", Some("tenant-a")).await;
        let events = enqueue(&dal, "exec_events:e1", Some("tenant-a")).await;
        let notice = enqueue(&dal, "alert_webhook", Some("tenant-a")).await;
        let mine = scope("agent:a1", Some("tenant-a"));
        for id in [other_agent, events, notice] {
            assert_eq!(
                apply_client_ack(&dal, &mine, id).await.unwrap(),
                AckOutcome::Refused
            );
            assert_eq!(state_of(&dal, id).await, "pending");
        }
    }

    #[tokio::test]
    async fn an_ack_for_the_connections_own_row_applies_one_time() {
        let dal = outbox_db().await;
        let id = enqueue(&dal, "agent:a1", Some("tenant-a")).await;
        let mine = scope("agent:a1", Some("tenant-a"));
        let frame = format!(r#"{{"type":"ack","protocol_version":1,"id":{id}}}"#);
        assert!(matches!(
            handle_client_frame(&frame, &dal, &mine).await,
            FrameOutcome::Ok
        ));
        assert_eq!(state_of(&dal, id).await, "acked");
        assert_eq!(
            apply_client_ack(&dal, &mine, id).await.unwrap(),
            AckOutcome::Noop,
            "a second ack is a no-op"
        );
        assert_eq!(
            apply_client_ack(&dal, &mine, id + 1000).await.unwrap(),
            AckOutcome::Noop,
            "an unknown id is a no-op"
        );
    }

    /// A follower of an execution acks the events of its tenant. The platform
    /// admin view (no tenant) acks the rows with no tenant.
    #[tokio::test]
    async fn execution_event_rows_are_acked_by_a_connection_of_their_tenant() {
        let dal = outbox_db().await;
        let tenant_row = enqueue(&dal, "exec_events:e1", Some("tenant-a")).await;
        let admin_row = enqueue(&dal, "exec_events:e1", None).await;
        assert_eq!(
            apply_client_ack(&dal, &scope("exec_events:e1", Some("tenant-a")), tenant_row)
                .await
                .unwrap(),
            AckOutcome::Applied
        );
        assert_eq!(
            apply_client_ack(&dal, &scope("exec_events:e1", Some("tenant-a")), admin_row)
                .await
                .unwrap(),
            AckOutcome::Refused
        );
        assert_eq!(
            apply_client_ack(&dal, &scope("exec_events:e1", None), admin_row)
                .await
                .unwrap(),
            AckOutcome::Applied
        );
    }

    // ── CLOACINA-T-1319: reactor checkpoints on an agent's connection ──────

    fn checkpoint_frame(reactor: &str, epoch: i64, version: u64, state: &[u8]) -> String {
        use base64::Engine as _;
        serde_json::to_string(&ClientMessage::ReactorCheckpoint {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            reactor_name: reactor.to_string(),
            epoch,
            version,
            state: base64::engine::general_purpose::STANDARD.encode(state),
            firings: vec![cloacina::delivery::ReactorFiring {
                reactor: reactor.to_string(),
                payload: Some(vec![7]),
                fired_at_unix_ms: 1_800_000_000_000,
            }],
        })
        .unwrap()
    }

    /// The stored checkpoint of `rx` of `tenant-a` in `dal`, with its epoch.
    async fn stored(dal: &DAL) -> Option<(i64, Option<Vec<u8>>)> {
        dal.reactor_checkpoints()
            .get("tenant-a", "rx")
            .await
            .unwrap()
            .map(|row| (row.epoch, row.state))
    }

    /// A reactor `rx` of `tenant-a` owned by `agent:a1` at epoch 1.
    async fn owned_reactor(dal: &DAL) {
        let rows = dal.reactor_assignments();
        assert!(rows.insert_if_absent("tenant-a", "rx", "{}").await.unwrap());
        assert!(
            rows.place("tenant-a", "rx", 0, "{}", Some("a1"))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn the_owners_checkpoint_is_stored_with_its_firing_and_answered() {
        let dal = outbox_db().await;
        owned_reactor(&dal).await;
        let mine = scope("agent:a1", Some("tenant-a"));
        let frame = checkpoint_frame("rx", 1, 5, b"state-5");

        let answer = reactor_checkpoint_frame(&frame, &dal, Some(&dal), &mine).await;
        assert_eq!(
            answer,
            Some(ServerMessage::ReactorCheckpointStored {
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                reactor_name: "rx".to_string(),
                epoch: 1,
                version: 5,
            })
        );
        assert_eq!(stored(&dal).await, Some((1, Some(b"state-5".to_vec()))));
        // An ack is not a reactor checkpoint.
        let ack = r#"{"type":"ack","protocol_version":1,"id":1}"#;
        assert_eq!(
            reactor_checkpoint_frame(ack, &dal, Some(&dal), &mine).await,
            None
        );
    }

    #[tokio::test]
    async fn a_checkpoint_of_an_agent_that_is_not_the_owner_is_refused_and_not_stored() {
        let dal = outbox_db().await;
        owned_reactor(&dal).await;
        let refused = Some(ServerMessage::ReactorCheckpointRefused {
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            reactor_name: "rx".to_string(),
            epoch: 1,
        });
        // Another agent of the tenant; the same agent id in another tenant;
        // a recipient that is not an agent.
        for other in [
            scope("agent:a2", Some("tenant-a")),
            scope("agent:a1", Some("tenant-b")),
            scope("exec_events:1", Some("tenant-a")),
        ] {
            let frame = checkpoint_frame("rx", 1, 9, b"theirs");
            assert_eq!(
                reactor_checkpoint_frame(&frame, &dal, Some(&dal), &other).await,
                refused,
                "{other:?}"
            );
        }
        // The reactor moves to a2: a1's late checkpoint of epoch 1 is refused.
        assert!(
            dal.reactor_assignments()
                .place("tenant-a", "rx", 1, "{}", Some("a2"))
                .await
                .unwrap()
        );
        let late = checkpoint_frame("rx", 1, 10, b"late");
        let mine = scope("agent:a1", Some("tenant-a"));
        assert_eq!(
            reactor_checkpoint_frame(&late, &dal, Some(&dal), &mine).await,
            refused
        );
        assert_eq!(
            stored(&dal).await,
            None,
            "nothing of the refused checkpoints is stored"
        );
    }

    /// CLOACINA-T-1379: the checkpoint is a row of the tenant's database. The
    /// tenant's DAL writes and reads it. The global database, with the owner agent
    /// and the epoch, has no checkpoint. Two databases stand for the global schema
    /// and the tenant's schema.
    #[tokio::test]
    async fn a_checkpoint_is_stored_in_the_tenants_database_not_in_the_global_one() {
        use base64::Engine as _;
        let global = outbox_db().await;
        let tenant = outbox_db().await;
        owned_reactor(&global).await;
        let mine = scope("agent:a1", Some("tenant-a"));

        let frame = checkpoint_frame("rx", 1, 5, b"state-5");
        let answer = reactor_checkpoint_frame(&frame, &global, Some(&tenant), &mine).await;
        assert!(
            matches!(
                answer,
                Some(ServerMessage::ReactorCheckpointStored { version: 5, .. })
            ),
            "{answer:?}"
        );
        assert_eq!(stored(&tenant).await, Some((1, Some(b"state-5".to_vec()))));
        assert_eq!(
            stored(&global).await,
            None,
            "no tenant data in the global database"
        );

        // The start reads it from the tenant's database.
        let id = enqueue(&global, "agent:a1", Some("tenant-a")).await;
        let start = fresh_reactor_start(start_push(id, 1), &global, Some(&tenant), &mine)
            .await
            .unwrap();
        assert_eq!(
            checkpoint_in(&start),
            Some(base64::engine::general_purpose::STANDARD.encode(b"state-5"))
        );

        // A connection of a tenant whose database is not open stores
        // nothing: the answer is "not stored", and the agent sends again.
        let answer = reactor_checkpoint_frame(
            &checkpoint_frame("rx", 1, 6, b"state-6"),
            &global,
            None,
            &mine,
        )
        .await;
        assert!(
            matches!(
                answer,
                Some(ServerMessage::ReactorCheckpointStored { version: 0, .. })
            ),
            "{answer:?}"
        );
        assert_eq!(stored(&global).await, None);
        assert_eq!(stored(&tenant).await, Some((1, Some(b"state-5".to_vec()))));
    }

    /// CLOACINA-T-1379: the owner and the checkpoint are in two tables. A
    /// takeover can occur between the read of the owner and the write of the
    /// checkpoint. The old owner must not then write over the start point of the
    /// new owner. The test stops the old owner after its read of the global row.
    /// The old owner then writes with the DAL call that the handler makes next.
    #[tokio::test]
    async fn a_stale_owner_does_not_write_over_the_checkpoint_of_the_next_owner() {
        let global = outbox_db().await;
        let tenant = outbox_db().await;
        owned_reactor(&global).await;
        let a1 = scope("agent:a1", Some("tenant-a"));
        let a2 = scope("agent:a2", Some("tenant-a"));
        let first = checkpoint_frame("rx", 1, 1, b"one");
        assert!(matches!(
            reactor_checkpoint_frame(&first, &global, Some(&tenant), &a1).await,
            Some(ServerMessage::ReactorCheckpointStored { version: 1, .. })
        ));

        // a1 passed the read of the global row at epoch 1. Then the reactor
        // moves to a2, and a2's start goes out with checkpoint "one".
        assert!(
            global
                .reactor_assignments()
                .is_owner("tenant-a", "rx", "a1", 1)
                .await
                .unwrap()
        );
        assert!(
            global
                .reactor_assignments()
                .place("tenant-a", "rx", 1, "{}", Some("a2"))
                .await
                .unwrap()
        );
        let id = enqueue(&global, "agent:a2", Some("tenant-a")).await;
        let mut start = start_push(id, 2);
        if let ServerMessage::Push { recipient, .. } = &mut start {
            *recipient = "agent:a2".to_string();
        }
        assert!(
            fresh_reactor_start(start, &global, Some(&tenant), &a2)
                .await
                .is_some()
        );
        assert_eq!(stored(&tenant).await, Some((2, Some(b"one".to_vec()))));

        // a1's write of epoch 1 now: the row's own compare refuses it.
        assert!(
            !tenant
                .reactor_checkpoints()
                .store("tenant-a", "rx", 1, 2, b"late".to_vec())
                .await
                .unwrap()
        );
        // And through the handler, the global row refuses it first.
        let late = checkpoint_frame("rx", 1, 3, b"late");
        assert!(matches!(
            reactor_checkpoint_frame(&late, &global, Some(&tenant), &a1).await,
            Some(ServerMessage::ReactorCheckpointRefused { .. })
        ));
        // a2 stores at epoch 2.
        let next = checkpoint_frame("rx", 2, 1, b"two");
        assert!(matches!(
            reactor_checkpoint_frame(&next, &global, Some(&tenant), &a2).await,
            Some(ServerMessage::ReactorCheckpointStored { version: 1, .. })
        ));
        assert_eq!(stored(&tenant).await, Some((2, Some(b"two".to_vec()))));
    }

    /// CLOACINA-T-1367: the server records the metrics of the owner at the
    /// current epoch, with its tenant. It ignores the metrics of another agent,
    /// and of the same agent id in another tenant. It also ignores a recipient
    /// that is not an agent, and an epoch that is over. The recorder is local to
    /// this thread. Thus the test runs its own current-thread runtime.
    #[test]
    fn metrics_are_recorded_only_from_the_owner_of_the_reactor() {
        use cloacina::reactor::metrics_relay::{MetricsDelta, Series};
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let frame = |epoch: i64, by: u64| {
            let delta = MetricsDelta {
                counters: vec![(
                    Series::new(
                        "cloacina_reactor_firings_total",
                        &[("graph", "rx"), ("reactor", "rx")],
                    ),
                    by,
                )],
                ..Default::default()
            };
            serde_json::to_string(&ClientMessage::ReactorMetrics {
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                reactor_name: "rx".to_string(),
                epoch,
                metrics: serde_json::to_string(&delta).unwrap(),
            })
            .unwrap()
        };
        let line = |text: &str, start: &str| -> Option<String> {
            text.lines()
                .find(|l| l.starts_with(start))
                .map(str::to_string)
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        metrics::with_local_recorder(&recorder, || {
            rt.block_on(async {
                let dal = outbox_db().await;
                owned_reactor(&dal).await;
                let mine = scope("agent:a1", Some("tenant-a"));
                handle_client_frame(&frame(1, 3), &dal, &mine).await;
                for other in [
                    scope("agent:a2", Some("tenant-a")),
                    scope("agent:a1", Some("tenant-b")),
                    scope("exec_events:1", Some("tenant-a")),
                ] {
                    handle_client_frame(&frame(1, 100), &dal, &other).await;
                }
                // An epoch the agent does not own.
                handle_client_frame(&frame(2, 100), &dal, &mine).await;
                // The reactor moves to a2: a late frame of a1 is not taken,
                // and a2's is added to the same series.
                assert!(
                    dal.reactor_assignments()
                        .place("tenant-a", "rx", 1, "{}", Some("a2"))
                        .await
                        .unwrap()
                );
                handle_client_frame(&frame(1, 100), &dal, &mine).await;
                let theirs = scope("agent:a2", Some("tenant-a"));
                handle_client_frame(&frame(2, 4), &dal, &theirs).await;
            });
        });
        let text = handle.render();
        assert_eq!(
            line(&text, "cloacina_reactor_firings_total{").as_deref(),
            Some(r#"cloacina_reactor_firings_total{graph="rx",reactor="rx",tenant="tenant-a"} 7"#),
            "{text}"
        );
        assert_eq!(
            line(&text, "cloacina_reactor_metrics_refused_total{").as_deref(),
            Some(r#"cloacina_reactor_metrics_refused_total{reason="not_owner"} 5"#),
            "{text}"
        );
    }

    fn start_push(id: i64, epoch: i64) -> ServerMessage {
        let packet = cloacina::fleet::ReactorStartPacket {
            protocol_version: 1,
            tenant_id: Some("tenant-a".to_string()),
            reactor_name: "rx".to_string(),
            epoch,
            packages: Vec::new(),
            memory_bytes: None,
            checkpoint: None,
            limits: Default::default(),
        };
        ServerMessage::push(
            id,
            cloacina::fleet::REACTOR_PACKET_KIND,
            "agent:a1",
            Some("tenant-a".to_string()),
            &serde_json::to_vec(&packet).unwrap(),
        )
    }

    fn checkpoint_in(frame: &ServerMessage) -> Option<String> {
        let bytes = frame.decode_push_payload().unwrap();
        serde_json::from_slice::<cloacina::fleet::ReactorStartPacket>(&bytes)
            .unwrap()
            .checkpoint
    }

    #[tokio::test]
    async fn a_start_goes_out_with_the_checkpoint_stored_at_that_moment() {
        use base64::Engine as _;
        let dal = outbox_db().await;
        owned_reactor(&dal).await;
        let mine = scope("agent:a1", Some("tenant-a"));
        let id = enqueue(&dal, "agent:a1", Some("tenant-a")).await;

        // Nothing stored yet: the start has no checkpoint.
        let first = fresh_reactor_start(start_push(id, 1), &dal, Some(&dal), &mine)
            .await
            .unwrap();
        assert_eq!(checkpoint_in(&first), None);

        // The same start, sent again after a checkpoint was stored (the
        // agent restarted): it has that checkpoint.
        assert!(
            dal.reactor_checkpoints()
                .store("tenant-a", "rx", 1, 3, b"state-3".to_vec())
                .await
                .unwrap()
        );
        let again = fresh_reactor_start(start_push(id, 1), &dal, Some(&dal), &mine)
            .await
            .unwrap();
        assert_eq!(
            checkpoint_in(&again),
            Some(base64::engine::general_purpose::STANDARD.encode(b"state-3"))
        );

        // A frame of another kind is not touched.
        let work = ServerMessage::push(id, "agent_work", "agent:a1", None, b"{}");
        assert_eq!(
            fresh_reactor_start(work.clone(), &dal, Some(&dal), &mine).await,
            Some(work)
        );

        // The reactor moves: the old owner's start is closed, not sent.
        assert!(
            dal.reactor_assignments()
                .place("tenant-a", "rx", 1, "{}", Some("a2"))
                .await
                .unwrap()
        );
        assert_eq!(
            fresh_reactor_start(start_push(id, 1), &dal, Some(&dal), &mine).await,
            None
        );
        assert_eq!(state_of(&dal, id).await, "acked");
    }

    #[tokio::test]
    async fn an_event_is_sent_only_to_the_owner_of_its_reactor() {
        let dal = outbox_db().await;
        owned_reactor(&dal).await;
        let wake = WakeHandle::new();
        let kind = cloacina::fleet::reactor_event_kind("rx");
        let event = |id: i64, recipient: &str| {
            ServerMessage::push(
                id,
                kind.clone(),
                recipient,
                Some("tenant-a".to_string()),
                b"{}",
            )
        };
        let recipient_of = |id: i64| {
            let dal = dal.clone();
            async move {
                dal.delivery_outbox()
                    .get(id)
                    .await
                    .unwrap()
                    .unwrap()
                    .recipient
            }
        };

        // The owner gets it.
        let id = enqueue(&dal, "agent:a1", Some("tenant-a")).await;
        let mine = scope("agent:a1", Some("tenant-a"));
        assert!(
            owned_reactor_event(event(id, "agent:a1"), &dal, &mine, &wake)
                .await
                .is_some()
        );

        // Another agent of the tenant does not: the row goes to the owner.
        let stray = enqueue(&dal, "agent:a2", Some("tenant-a")).await;
        let theirs = scope("agent:a2", Some("tenant-a"));
        assert!(
            owned_reactor_event(event(stray, "agent:a2"), &dal, &theirs, &wake)
                .await
                .is_none()
        );
        assert_eq!(recipient_of(stray).await, "agent:a1");
        assert_eq!(state_of(&dal, stray).await, "pending");

        // The reactor has no owner: the row waits on hold.
        assert!(
            dal.reactor_assignments()
                .place("tenant-a", "rx", 1, "{}", None)
                .await
                .unwrap()
        );
        assert!(
            owned_reactor_event(event(id, "agent:a1"), &dal, &mine, &wake)
                .await
                .is_none()
        );
        assert_eq!(
            recipient_of(id).await,
            cloacina::fleet::reactor_hold_recipient("rx")
        );
    }
}

#[cfg(test)]
mod connection_tenant_tests {
    use super::*;

    fn key(tenant: Option<&str>, is_admin: bool, role: &str) -> AuthenticatedKey {
        AuthenticatedKey {
            key_id: uuid::Uuid::new_v4(),
            name: "t".into(),
            permissions: role.into(),
            tenant_id: tenant.map(str::to_string),
            is_admin,
            max_priority: None,
            expires_at: None,
            renewed_from: None,
        }
    }

    // CLOACINA-T-1053: a connection with no tenant is the admin view, so only
    // an admin key gets one.
    #[test]
    fn admin_key_connects_with_no_tenant() {
        assert_eq!(connection_tenant(&key(None, true, "admin")).unwrap(), None);
    }

    #[test]
    fn tenant_key_connects_under_its_tenant() {
        for tenant in ["acme", "public"] {
            assert_eq!(
                connection_tenant(&key(Some(tenant), false, "read")).unwrap(),
                Some(tenant.to_string())
            );
        }
    }

    /// The server refuses the key that an OIDC `_` rule makes, whatever its role.
    /// Otherwise the key subscribes as the admin view, and gets the operations
    /// stream of all tenants.
    #[test]
    fn no_tenant_non_admin_key_is_refused() {
        for role in ["read", "write", "admin"] {
            let err = connection_tenant(&key(None, false, role)).unwrap_err();
            assert_eq!(err.status, axum::http::StatusCode::FORBIDDEN);
            assert_eq!(err.code, "tenant_access_denied");
        }
    }
}
