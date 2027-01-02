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

//! The health endpoints of the computation graphs.
//!
//! - `GET /v1/health/accumulators`: all accumulators, with their status
//! - `GET /v1/health/graphs`: the loaded computation graphs, with their status
//! - `GET /v1/health/graphs/{name}`: the health of one graph
//!
//! The endpoint meaning comes from CLOACINA-D-0011: "currently running graph
//! instances with their operational state". It is not a catalog of all the
//! registered graphs, also those that do not run.

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::IntoResponse,
};

use tracing::warn;

use cloacina::computation_graph::types::{InputCache, SourceName, serialize as serialize_boundary};
use cloacina::dal::UnifiedRegistryStorage;
use cloacina::reactor::endpoints::{EndpointScope, KeyContext, ReactorOp};
use cloacina::reactor::runtime::ManualCommand;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::security::audit;
use cloacina_api_types::{
    AccumulatorStatus, DeclaredSurface, FireMode, FireReactorRequest, FireReactorResponse,
    GraphStatus, InjectAccumulatorRequest, InjectAccumulatorResponse, ListResponse, ReactorFire,
    ReactorFireTimeseries, ReactorStatus,
};

use crate::AppState;
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::executions::{validate_declared_params, validate_value_against_schema};
use crate::routes::json_body::ApiJson;

/// Makes a `KeyContext` from the `AuthenticatedKey` for the policy checks.
/// CLOACINA-T-0579.
fn key_context<'a>(auth: &'a AuthenticatedKey) -> KeyContext<'a> {
    KeyContext {
        key_id: &auth.key_id,
        tenant_id: auth.tenant_id.as_deref(),
        is_admin: auth.is_admin,
    }
}

/// Decides from its tenant scope whether the caller can see a graph.
/// CLOACINA-T-0579, CLOACINA-T-1053.
///
/// - An admin key sees each graph.
/// - A tenant key sees the graphs of its own tenant. `public` is a tenant:
///   its graphs carry `Some("public")`, and only a `public` key sees them.
/// - A key with no tenant that is not an admin sees no graph.
/// - Only an admin sees a graph with no tenant. The server loads no such graph.
fn graph_visible(auth: &AuthenticatedKey, graph_tenant: Option<&str>) -> bool {
    key_context(auth).may_act_for(graph_tenant)
}

/// The package registry of a tenant's database (the tenant pool,
/// CLOACINA-T-1080). It holds the declared surfaces of the tenant's reactors
/// and accumulators. `None` when the server cannot open the database.
/// CLOACINA-T-1247.
async fn tenant_registry(
    state: &AppState,
    tenant: &str,
) -> Option<WorkflowRegistryImpl<UnifiedRegistryStorage>> {
    let db = match state
        .tenant_databases
        .resolve(tenant, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            warn!("tenant database of '{}' unavailable: {}", tenant, e);
            return None;
        }
    };
    WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db).ok()
}

/// The tenant whose declared surfaces a caller reads for a name
/// (CLOACINA-T-1247).
///
/// A tenant key reads its own tenant. These paths name no tenant. Thus a
/// platform admin reads the tenant of the loaded surface, as the endpoint
/// registry does for an admin. That is the admin key's own tenant when that
/// tenant has the name. Else it is the one tenant that has the name. `None`
/// for a name in more than one tenant, or in no tenant.
fn surface_tenant(auth: &AuthenticatedKey, tenants_with_name: &[Option<String>]) -> Option<String> {
    if !auth.is_admin {
        return auth.tenant_id.clone();
    }
    if let Some(own) = auth.tenant_id.as_deref()
        && tenants_with_name.iter().any(|t| t.as_deref() == Some(own))
    {
        return Some(own.to_string());
    }
    let mut tenants: Vec<&str> = tenants_with_name
        .iter()
        .filter_map(|t| t.as_deref())
        .collect();
    tenants.sort_unstable();
    tenants.dedup();
    match tenants.as_slice() {
        [one] => Some(one.to_string()),
        _ => None,
    }
}

/// The tenant whose declared slots a caller reads for the reactor `name`.
async fn reactor_tenant(state: &AppState, auth: &AuthenticatedKey, name: &str) -> Option<String> {
    if !auth.is_admin {
        return auth.tenant_id.clone();
    }
    let tenants: Vec<Option<String>> = state
        .graph_scheduler
        .list_reactors()
        .await
        .into_iter()
        .filter(|r| r.name == name)
        .map(|r| r.tenant_id)
        .collect();
    surface_tenant(auth, &tenants)
}

/// The tenant whose declared slot a caller reads for the accumulator `name`.
async fn accumulator_tenant(
    state: &AppState,
    auth: &AuthenticatedKey,
    name: &str,
) -> Option<String> {
    if !auth.is_admin {
        return auth.tenant_id.clone();
    }
    let ctx = key_context(auth);
    if let Some(descriptor) = state
        .endpoint_registry
        .accumulator_descriptor(name, EndpointScope::from_key_context(&ctx))
        .await
    {
        return descriptor.tenant_id;
    }
    let foreign = state
        .graph_scheduler
        .foreign_reactor_for_accumulator(
            cloacina::TenantScope {
                tenant_id: ctx.tenant_id,
                is_admin: ctx.is_admin,
            },
            name,
        )
        .await?;
    foreign.tenant_id
}

/// CLOACINA-T-1312: the caller sees no graph `name` on this replica. Then the
/// function runs a load pass now for the caller's tenant. Thus this replica
/// loads a graph in service that it did not load yet, before the route looks
/// again.
async fn load_graph_if_missing(state: &AppState, auth: &AuthenticatedKey, name: &str) {
    let seen = state
        .graph_scheduler
        .list_graphs()
        .await
        .into_iter()
        .any(|g| g.name == name && graph_visible(auth, g.tenant_id.as_deref()));
    if !seen {
        crate::package_load::load_for_caller(state, auth).await;
    }
}

/// CLOACINA-T-1312: [`load_graph_if_missing`] for a reactor.
pub(crate) async fn load_reactor_if_missing(state: &AppState, auth: &AuthenticatedKey, name: &str) {
    if !reactor_visible(state, auth, name).await {
        crate::package_load::load_for_caller(state, auth).await;
    }
}

/// CLOACINA-T-1312: [`load_graph_if_missing`] for an accumulator, here or in
/// the reactor of another replica.
pub(crate) async fn load_accumulator_if_missing(
    state: &AppState,
    auth: &AuthenticatedKey,
    name: &str,
) {
    if !accumulator_visible(state, auth, name).await {
        crate::package_load::load_for_caller(state, auth).await;
    }
}

/// GET /v1/health/accumulators: lists the registered accumulators with their
/// health, filtered by the caller's authorization. CLOACINA-T-0579 / SEC-05.
#[utoipa::path(
    get,
    path = "/v1/health/accumulators",
    summary = "List accumulators",
    description = "The registered accumulators the caller may see, with their health.",
    tag = "graphs",
    responses(
        (status = 200, description = "Registered accumulators with health, filtered by authorization", body = ListResponse<AccumulatorStatus>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_accumulators(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    // CLOACINA-T-1321: with the graph runner, from what the agents report.
    if let Some(assigner) = crate::reactor_assigner::current() {
        return match visible_reactors(&assigner, &auth).await {
            Ok(reactors) => Json(ListResponse::new(
                reactors
                    .iter()
                    .flat_map(|r| reported_accumulators(r, chrono::Utc::now()))
                    .collect::<Vec<_>>(),
            ))
            .into_response(),
            Err(e) => e.into_response(),
        };
    }
    let ctx = key_context(&auth);
    let accumulators_with_health = state
        .endpoint_registry
        .list_accumulators_with_health_for_key(&ctx)
        .await;

    // COLLIERY-I-0127 follow-up: enrich each accumulator with the discoverability
    // descriptor it self-registered at load (parent reactor + tenant), so the
    // list surfaces the relationship, not just name + health.
    let mut accumulators: Vec<AccumulatorStatus> =
        Vec::with_capacity(accumulators_with_health.len());
    // CLOACINA-T-0921: endpoint lookups are `(tenant, name)`-scoped; use the
    // caller's own scope so a name shared with another tenant resolves to the
    // caller's entry, never the other tenant's.
    let scope = EndpointScope::from_key_context(&ctx);
    for (name, health, freshness) in accumulators_with_health {
        let descriptor = state
            .endpoint_registry
            .accumulator_descriptor(&name, scope)
            .await;
        // CLOACINA-T-0765: promote freshness from the runtime probe (None until the
        // accumulator has emitted / on runtimes predating the probe).
        let last_event_at = freshness
            .as_ref()
            .and_then(|f| f.last_event_ms())
            .map(|ms| {
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
                    .map(|dt| dt.to_rfc3339())
                    .unwrap_or_default()
            });
        let events_total = freshness.as_ref().map(|f| f.events_total());
        // CLOACINA-T-0744: buffer fill for buffering kinds (batch/state), from the
        // same shared probe — the health API mirrors the Prometheus gauge.
        let buffer_depth = freshness.as_ref().and_then(|f| f.buffer_depth());
        let buffer_capacity = freshness.as_ref().and_then(|f| f.buffer_capacity());
        // CLOACINA-T-0776: operator-inject count + last-inject time, so the UI can
        // mark accumulators that a human has manually injected into.
        let (operator_injects, last_operator_inject_at) = match state
            .endpoint_registry
            .accumulator_inject_stat(&name, scope)
            .await
        {
            Some((count, ms)) => (
                count,
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
                    .map(|dt| dt.to_rfc3339()),
            ),
            None => (0, None),
        };
        accumulators.push(AccumulatorStatus {
            state: Some(health.to_string()),
            status: serde_json::to_value(health).unwrap_or(serde_json::Value::Null),
            reactor: descriptor.as_ref().map(|d| d.reactor.clone()),
            tenant_id: descriptor.and_then(|d| d.tenant_id),
            last_event_at,
            events_total,
            buffer_depth,
            buffer_capacity,
            error: None,
            operator_injects,
            last_operator_inject_at,
            name,
        });
    }

    // CLOACINA-T-0594 / API-03: unified `{items, total}` envelope.
    Json(ListResponse::new(accumulators)).into_response()
}

/// GET /v1/health/reactors: lists the loaded reactors that the caller can see
/// (CLOACINA-T-0742). The list starts from the reactors. Thus it includes the
/// reactors with no bound graph, which `list_graphs` omits. Visibility uses
/// the same tenant gate as the graphs.
#[utoipa::path(
    get,
    path = "/v1/health/reactors",
    summary = "List reactors",
    description = "The loaded reactors the caller may see, with reactors that have no graph.",
    tag = "graphs",
    responses(
        (status = 200, description = "Loaded reactors visible to the caller", body = ListResponse<ReactorStatus>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_reactors(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    // CLOACINA-T-1321: with the graph runner, from what the agents report.
    if let Some(assigner) = crate::reactor_assigner::current() {
        return match visible_reactors(&assigner, &auth).await {
            Ok(reactors) => Json(ListResponse::new(
                reactors
                    .iter()
                    .flat_map(|r| reported_reactor_statuses(r, chrono::Utc::now()))
                    .collect::<Vec<_>>(),
            ))
            .into_response(),
            Err(e) => e.into_response(),
        };
    }
    let loaded = state.graph_scheduler.list_reactors().await;

    let reactors: Vec<ReactorStatus> = loaded
        .into_iter()
        .filter(|r| graph_visible(&auth, r.tenant_id.as_deref()))
        .map(|r| {
            let health = r
                .health
                .as_ref()
                .map(|h| serde_json::to_value(h).unwrap_or(serde_json::json!("unknown")))
                .unwrap_or(
                    serde_json::json!({"state": if !r.running { "stopped" } else { "running" }}),
                );
            // CLOACINA-T-1380: a reactor whose state is over the checkpoint
            // maximum shows as a reactor on an agent does.
            let health = match state
                .graph_scheduler
                .checkpoint_over_max(r.tenant_id.as_deref(), &r.name)
            {
                Some(over) => cloacina::reactor::report::health_over_checkpoint_max(&health, &over),
                None => health,
            };
            ReactorStatus {
                name: r.name,
                health,
                accumulators: r.accumulators,
                reaction_mode: Some(r.reaction_mode),
                input_strategy: Some(r.input_strategy),
                bound_graphs: r.bound_graphs,
                paused: r.paused,
                fires: r.fires,
                last_fired_at: r
                    .last_fire_unix_ms
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .map(|dt| dt.to_rfc3339()),
                // The reactor runs in this process: it has no owner agent.
                owner_agent_id: None,
                epoch: None,
                reported_at: None,
            }
        })
        .collect();

    Json(ListResponse::new(reactors)).into_response()
}

/// GET /v1/health/graphs: lists the loaded graphs that the caller can see.
/// CLOACINA-T-0579 / SEC-05.
#[utoipa::path(
    get,
    path = "/v1/health/graphs",
    summary = "List computation graphs",
    description = "The loaded graphs the caller may see, with their health.",
    tag = "graphs",
    responses(
        (status = 200, description = "Loaded graphs visible to the caller", body = ListResponse<GraphStatus>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_graphs(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    // CLOACINA-T-1321: with the graph runner, from what the agents report.
    if let Some(assigner) = crate::reactor_assigner::current() {
        return match visible_reactors(&assigner, &auth).await {
            Ok(reactors) => Json(ListResponse::new(
                reactors
                    .iter()
                    .flat_map(|r| reported_graphs(r, chrono::Utc::now()))
                    .collect::<Vec<_>>(),
            ))
            .into_response(),
            Err(e) => e.into_response(),
        };
    }
    let loaded = state.graph_scheduler.list_graphs().await;

    let graphs: Vec<GraphStatus> = loaded
        .into_iter()
        .filter(|g| graph_visible(&auth, g.tenant_id.as_deref()))
        .map(|g| {
            let health = g
                .health
                .as_ref()
                .map(|h| serde_json::to_value(h).unwrap_or(serde_json::json!("unknown")))
                .unwrap_or(
                    serde_json::json!({"state": if !g.running { "stopped" } else { "running" }}),
                );
            GraphStatus {
                name: g.name,
                health,
                accumulators: g.accumulators,
                // `paused` reflects the pause state of the graph's reactor.
                paused: g.paused,
                topology: g
                    .topology
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok()),
                reactor: g.reactor,
                reaction_mode: Some(g.reaction_mode),
                input_strategy: Some(g.input_strategy),
                fires: g.fires,
                last_fired_at: g
                    .last_fire_unix_ms
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .map(|dt| dt.to_rfc3339()),
                // Detail-only (CLOACINA-T-0773): resolving the source package per
                // row would add a registry scan per graph; the list doesn't use
                // it. The single-graph endpoint populates it.
                source_package: None,
                graph_doc: None,
                node_docs: Vec::new(),
            }
        })
        .collect();

    // CLOACINA-T-0594 / API-03: unified `{items, total}` envelope.
    Json(ListResponse::new(graphs)).into_response()
}

/// GET /v1/health/graphs/{name}: the health of one graph, gated by the
/// caller's authorization. A request across tenants gets 404, not 403. Thus an
/// attacker cannot probe for the graph names of a tenant. CLOACINA-T-0579.
#[utoipa::path(
    get,
    path = "/v1/health/graphs/{name}",
    summary = "Read a computation graph",
    description = "A graph of another tenant answers 404, not 403, so its name cannot be probed.",
    tag = "graphs",
    params(("name" = String, Path, description = "Graph name")),
    responses(
        (status = 200, description = "Single graph health", body = GraphStatus),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No loaded graph of this name is visible to the caller. Codes: `graph_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_graph(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    // CLOACINA-T-1321: with the graph runner, from what the agents report.
    if let Some(assigner) = crate::reactor_assigner::current() {
        return runner_get_graph(&state, &auth, &assigner, &name).await;
    }
    load_graph_if_missing(&state, &auth, &name).await;
    let loaded = state.graph_scheduler.list_graphs().await;

    let found = loaded
        .into_iter()
        .find(|g| g.name == name && graph_visible(&auth, g.tenant_id.as_deref()));

    if let Some(g) = found {
        let health = g
            .health
            .as_ref()
            .map(|h| serde_json::to_value(h).unwrap_or(serde_json::json!("unknown")))
            .unwrap_or(
                serde_json::json!({"state": if !g.running { "stopped" } else { "running" }}),
            );

        // CLOACINA-T-0773: resolve which registered package's retained source
        // defines this graph's nodes, so the UI can fetch it and show node code.
        // Match the registry's declared surfaces by the reactor name, then by any
        // accumulator. `None` when nothing matches (untyped package / unknown).
        // CLOACINA-T-1247: in the registry of the graph's own tenant.
        let registry = match g.tenant_id.as_deref() {
            Some(tenant) => tenant_registry(&state, tenant).await,
            None => None,
        };
        let source_package = {
            match &registry {
                Some(registry) => {
                    let mut pkg = None;
                    if let Some(reactor) = g.reactor.as_deref() {
                        pkg = registry
                            .find_package_for_surface("reactor", reactor)
                            .await
                            .ok()
                            .flatten();
                    }
                    if pkg.is_none() {
                        for acc in &g.accumulators {
                            if let Ok(Some(p)) =
                                registry.find_package_for_surface("accumulator", acc).await
                            {
                                pkg = Some(p);
                                break;
                            }
                        }
                    }
                    pkg
                }
                None => None,
            }
        };
        // CLOACINA-T-1531: the docs of the graph and of its nodes.
        let (graph_doc, node_docs) = match &registry {
            Some(registry) => {
                graph_docs(registry, &g.name, g.reactor.as_deref(), &g.accumulators).await
            }
            None => (None, Vec::new()),
        };

        Json(GraphStatus {
            name: g.name,
            health,
            accumulators: g.accumulators,
            // `paused` reflects the pause state of the graph's reactor.
            paused: g.paused,
            topology: g
                .topology
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok()),
            reactor: g.reactor,
            reaction_mode: Some(g.reaction_mode),
            input_strategy: Some(g.input_strategy),
            fires: g.fires,
            last_fired_at: g
                .last_fire_unix_ms
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|dt| dt.to_rfc3339()),
            source_package,
            graph_doc,
            node_docs,
        })
        .into_response()
    } else {
        // CLOACINA-T-0642: normalized from a bare `{"error": ...}` body to the
        // standard ApiError shape (adds the machine-readable `code`).
        ApiError::not_found("graph_not_found", format!("graph '{}' not found", name))
            .into_response()
    }
}

/// Encodes one typed operator input into the boundary wire frame that the
/// reactor's `InputCache` holds (CLOACINA-T-0751).
///
/// This is the same encoding as the front door. The passthrough accumulator
/// sends the raw event bytes on (JSON text from the WebSocket). The
/// `BoundarySender` serializes them with bincode as `Vec<u8>`. The FFI bridge
/// then gets the original bytes back with `bincode::deserialize::<Vec<u8>>`,
/// and reads them as UTF-8 JSON (see `packaging_bridge::execute_graph_via_ffi`).
/// Thus the typed value of an operator must become
/// `bincode(serde_json::to_vec(value))`.
fn encode_boundary_input(value: &serde_json::Value) -> Result<Vec<u8>, String> {
    let json_bytes =
        serde_json::to_vec(value).map_err(|e| format!("failed to encode JSON: {}", e))?;
    serialize_boundary(&json_bytes).map_err(|e| format!("failed to encode boundary: {}", e))
}

/// POST /v1/health/reactors/{name}/fire: fires a running reactor by hand
/// (CLOACINA-T-0751).
///
/// The REST surface for operators on the reactor `ForceFire` / `FireWith`
/// mechanics, which were before only on the WebSocket. Two modes:
///
/// - `force_fire`: fires the graph with the current cache of the reactor, with
///   no change.
/// - `fire_with`: replaces the cache of the reactor with the typed `inputs`,
///   then fires. It replaces the full cache only, as the engine's
///   `replace_all` does. Version 1 has no partial or merge mode.
///
/// The server serializes the typed JSON `inputs` to the boundary wire
/// encoding. Thus operators never use raw `Vec<u8>`. The server encodes each
/// source value as the front-door accumulator path does. It renders the JSON
/// to UTF-8 bytes, then wraps those bytes with bincode (`bincode(Vec<u8>)`).
/// The passthrough accumulator and the FFI bridge expect that format.
///
/// Authorization uses the per-operation reactor policy (`ReactorOp::ForceFire`
/// / `ReactorOp::FireWith`), the same gate as the WS reactor endpoint. The
/// server writes an audit record for each successful fire. It marks the fire
/// `operator_injected`, because the fire does not come from the real event
/// source.
#[utoipa::path(
    post,
    path = "/v1/health/reactors/{name}/fire",
    summary = "Fire a reactor",
    description = "Fires a running reactor by hand: `force_fire` with the cached inputs, or `fire_with` with the given inputs. The policy of the reactor decides who may fire it.",
    tag = "graphs",
    params(("name" = String, Path, description = "Reactor name")),
    request_body = FireReactorRequest,
    responses(
        (status = 200, description = "Reactor fired", body = FireReactorResponse),
        (status = 400, description = "Invalid input payload. Codes: `empty_inputs`, `invalid_input`, `reactor_input_invalid`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission, or the policy of the reactor does not allow this operation for the key. Codes: `insufficient_permissions`, `reactor_op_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Reactor not found. Codes: `reactor_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
// Cognitive complexity 30 (limit 25), 23 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn fire_reactor(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(name): Path<String>,
    ApiJson(req): ApiJson<FireReactorRequest>,
) -> impl IntoResponse {
    // CLOACINA-T-1321: with the graph runner, the fire goes to the agent.
    if let Some(assigner) = crate::reactor_assigner::current() {
        return runner_fire(&state, &auth, &assigner, name, req).await;
    }
    load_reactor_if_missing(&state, &auth, &name).await;
    let ctx = key_context(&auth);

    // Per-op authZ — reuse the same policy the WS reactor endpoint enforces.
    let op = match req.mode {
        FireMode::ForceFire => ReactorOp::ForceFire,
        FireMode::FireWith => ReactorOp::FireWith,
    };
    if state
        .endpoint_registry
        .check_reactor_op_auth(&name, &ctx, &op)
        .await
        .is_err()
    {
        // 403 (not 404) mirrors the WS path, which reports the op as not
        // permitted rather than concealing the reactor's existence. Auth is
        // already required by the route layer, so the caller is known.
        return ApiError::forbidden(
            "reactor_op_denied",
            format!("operation {:?} not permitted on reactor '{}'", op, name),
        )
        .into_response();
    }

    // CLOACINA-T-0759: validate fire_with inputs against the reactor's declared
    // per-source boundary slots (when the package declares a typed interface).
    // Undeclared/untyped surfaces accept free-form input; registry errors fail
    // open. CLOACINA-T-1247: the surfaces come from the registry of the
    // caller's tenant, never from another tenant's package of the same name.
    if matches!(req.mode, FireMode::FireWith) && !req.inputs.is_empty() {
        let registry = match reactor_tenant(&state, &auth, &name).await {
            Some(tenant) => tenant_registry(&state, &tenant).await,
            None => None,
        };
        if let Some(registry) = registry {
            match registry.find_surface_input_slots("reactor", &name).await {
                Ok(slots) if !slots.is_empty() => {
                    let provided: serde_json::Map<String, serde_json::Value> = req
                        .inputs
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    let errors = validate_declared_params(&slots, Some(&provided));
                    if !errors.is_empty() {
                        return ApiError::bad_request(
                            "reactor_input_invalid",
                            format!("invalid reactor inputs: {}", errors.join("; ")),
                        )
                        .into_response();
                    }
                }
                Ok(_) => {}
                Err(e) => warn!("reactor declared-slots lookup failed for '{}': {}", name, e),
            }
        }
    }

    // Build the manual command. For `fire_with`, serialize each typed JSON
    // value to the boundary encoding server-side.
    let (command, sources_injected) = match req.mode {
        FireMode::ForceFire => (ManualCommand::ForceFire, Vec::new()),
        FireMode::FireWith => {
            if req.inputs.is_empty() {
                return ApiError::bad_request(
                    "empty_inputs",
                    "mode 'fire_with' requires a non-empty 'inputs' map",
                )
                .into_response();
            }

            let mut cache = InputCache::new();
            let mut sources: Vec<String> = Vec::with_capacity(req.inputs.len());
            for (source, value) in req.inputs {
                // Render the typed JSON to bytes, then wrap in the bincode
                // boundary frame the accumulator/FFI bridge expects.
                let boundary = match encode_boundary_input(&value) {
                    Ok(b) => b,
                    Err(e) => {
                        return ApiError::bad_request(
                            "invalid_input",
                            format!("source '{}': {}", source, e),
                        )
                        .into_response();
                    }
                };
                cache.update(SourceName::new(&source), boundary);
                sources.push(source);
            }
            sources.sort();
            (ManualCommand::FireWith(cache), sources)
        }
    };

    // CLOACINA-T-0921: resolve `{name}` inside the caller's own tenant.
    match state
        .endpoint_registry
        .send_to_reactor(
            &name,
            EndpointScope::from_key_context(&key_context(&auth)),
            command,
        )
        .await
    {
        Ok(()) => {
            audit::log_reactor_manual_fire(
                &name,
                auth.key_id.into(),
                &auth.name,
                auth.tenant_id.as_deref(),
                if matches!(req.mode, FireMode::ForceFire) {
                    "force_fire"
                } else {
                    "fire_with"
                },
                &sources_injected,
            );
            Json(FireReactorResponse {
                reactor: name,
                mode: req.mode.into(),
                sources_injected,
            })
            .into_response()
        }
        Err(e) => {
            // The registry only fails here if the reactor isn't registered
            // or its command channel is closed — surface as not-found.
            ApiError::not_found(
                "reactor_not_found",
                format!("reactor '{}' not available: {}", name, e),
            )
            .into_response()
        }
    }
}

/// The query of the recent-fires endpoint.
#[derive(serde::Deserialize)]
pub struct FiresQuery {
    /// The maximum number of fires to return, newest first. Default 50, at most 200.
    pub limit: Option<usize>,
}

/// True when the caller can see a reactor named `name`. The function uses
/// the graph tenant gate on the reactor list of the scheduler.
async fn reactor_visible(state: &AppState, auth: &AuthenticatedKey, name: &str) -> bool {
    state
        .graph_scheduler
        .list_reactors()
        .await
        .into_iter()
        .any(|r| r.name == name && graph_visible(auth, r.tenant_id.as_deref()))
}

/// GET /v1/health/reactors/{name}/fires: the recent fires, with outcome and
/// duration (CLOACINA-T-0766). It shows what fired, whether it completed, how
/// long it took, and why it failed.
#[utoipa::path(
    get,
    path = "/v1/health/reactors/{name}/fires",
    summary = "List the recent fires of a reactor",
    description = "Each fire with its outcome, its duration and its error.",
    tag = "graphs",
    params(("name" = String, Path, description = "Reactor name")),
    responses(
        (status = 200, description = "Recent fires, newest first", body = ListResponse<ReactorFire>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No loaded reactor of this name is visible to the caller. Codes: `reactor_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_reactor_fires(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(name): Path<String>,
    Query(q): Query<FiresQuery>,
) -> impl IntoResponse {
    // CLOACINA-T-1321: with the graph runner, from what the agent reports.
    if let Some(assigner) = crate::reactor_assigner::current() {
        return match runner_reactor(&assigner, &auth, &name).await {
            Ok(reactor) => {
                let limit = q.limit.unwrap_or(50).min(200);
                let fires: Vec<ReactorFire> = reactor
                    .report
                    .and_then(|mut r| r.fires.remove(&name))
                    .unwrap_or_default()
                    .into_iter()
                    .take(limit)
                    .collect();
                Json(ListResponse::new(fires)).into_response()
            }
            Err(e) => e.into_response(),
        };
    }
    load_reactor_if_missing(&state, &auth, &name).await;
    if !reactor_visible(&state, &auth, &name).await {
        return ApiError::not_found("reactor_not_found", format!("reactor '{}' not found", name))
            .into_response();
    }
    let limit = q.limit.unwrap_or(50).min(200);
    let fires: Vec<ReactorFire> = match state
        .endpoint_registry
        .get_reactor_handle(&name, EndpointScope::from_key_context(&key_context(&auth)))
        .await
    {
        Some(handle) => handle
            .stats
            .recent_fires(limit)
            .into_iter()
            .map(|f| ReactorFire {
                fired_at: chrono::DateTime::<chrono::Utc>::from_timestamp_millis(f.fired_at_ms)
                    .map(|d| d.to_rfc3339())
                    .unwrap_or_default(),
                ok: f.ok,
                error: f.error,
                duration_ms: f.duration_ms,
                inputs: f.inputs,
                outputs: f.outputs,
                manual: f.manual,
            })
            .collect(),
        None => Vec::new(),
    };
    Json(ListResponse::new(fires)).into_response()
}

/// GET /v1/health/reactors/{name}/fires/timeseries: the fires per minute in
/// the last 60 minutes (CLOACINA-T-0766), for the fire-activity heatmap.
#[utoipa::path(
    get,
    path = "/v1/health/reactors/{name}/fires/timeseries",
    summary = "Fires of a reactor per minute",
    description = "Counts for each of the last 60 minutes.",
    tag = "graphs",
    params(("name" = String, Path, description = "Reactor name")),
    responses(
        (status = 200, description = "Per-minute fire counts (oldest first)", body = ReactorFireTimeseries),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No loaded reactor of this name is visible to the caller. Codes: `reactor_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn reactor_fire_timeseries(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    // CLOACINA-T-1321: with the graph runner, from what the agent reports.
    if let Some(assigner) = crate::reactor_assigner::current() {
        return match runner_reactor(&assigner, &auth, &name).await {
            Ok(reactor) => Json(ReactorFireTimeseries {
                buckets: reactor
                    .report
                    .and_then(|mut r| r.timeseries.remove(&name))
                    .unwrap_or_else(|| vec![0; 60]),
            })
            .into_response(),
            Err(e) => e.into_response(),
        };
    }
    load_reactor_if_missing(&state, &auth, &name).await;
    if !reactor_visible(&state, &auth, &name).await {
        return ApiError::not_found("reactor_not_found", format!("reactor '{}' not found", name))
            .into_response();
    }
    let buckets = match state
        .endpoint_registry
        .get_reactor_handle(&name, EndpointScope::from_key_context(&key_context(&auth)))
        .await
    {
        Some(handle) => handle.stats.fire_timeseries(),
        None => vec![0; 60],
    };
    Json(ReactorFireTimeseries { buckets }).into_response()
}

// ---------------------------------------------------------------------------
// The reactor API of reactors that run on agents (CLOACINA-T-1321)
// ---------------------------------------------------------------------------

use crate::reactor_assigner::{ReactorAssigner, ReportedReactor};

/// The reactors that the caller can see: those of its tenant, or all of them
/// for a platform admin.
async fn visible_reactors(
    assigner: &ReactorAssigner,
    auth: &AuthenticatedKey,
) -> Result<Vec<ReportedReactor>, ApiError> {
    let reactors = assigner
        .reactors()
        .await
        .map_err(|e| ApiError::internal_logged("reactor assignments read failed", &e))?;
    let mut reactors: Vec<ReportedReactor> = reactors
        .into_iter()
        .filter(|r| graph_visible(auth, r.tenant()))
        .collect();
    assigner.explain_waits(&mut reactors).await;
    Ok(reactors)
}

/// The reactor `name`, when the caller can see it. Else 404, as for a reactor
/// of another tenant.
pub(crate) async fn runner_reactor(
    assigner: &ReactorAssigner,
    auth: &AuthenticatedKey,
    name: &str,
) -> Result<ReportedReactor, ApiError> {
    let mut found: Vec<ReportedReactor> = visible_reactors(assigner, auth)
        .await?
        .into_iter()
        .filter(|r| r.row.reactor_name == name)
        .collect();
    if found.len() > 1 {
        return Err(ApiError::bad_request(
            "reactor_ambiguous",
            format!("reactor '{name}' is in more than one tenant; use a key of the tenant"),
        ));
    }
    found.pop().ok_or_else(|| {
        ApiError::not_found("reactor_not_found", format!("reactor '{name}' not found"))
    })
}

/// Whether the report of the owner counts: the reactor has an owner now.
/// With no owner, the report is from an agent that no longer exists.
fn live_report(reactor: &ReportedReactor) -> Option<&cloacina::reactor::report::RunnerReport> {
    reactor
        .report
        .as_ref()
        .filter(|_| reactor.row.agent_id.is_some())
}

/// Whether the last report of the owner is stale at `now`: older than
/// [`REPORT_STALE_AFTER`], which is three refreshes of a worker's report. The
/// owner is live, and its worker does not report. (If the owner is dead, the
/// dead-agent sweep takes the reactor from it, and it shows as `unassigned`.)
fn report_is_stale(reactor: &ReportedReactor, now: chrono::DateTime<chrono::Utc>) -> bool {
    use cloacina::reactor::report::REPORT_STALE_AFTER;
    live_report(reactor).is_some()
        && reactor.reported_at.is_some_and(|at| {
            now.signed_duration_since(at)
                .to_std()
                .is_ok_and(|age| age > REPORT_STALE_AFTER)
        })
}

/// The health that the API shows for a part of `reactor` whose last report
/// said `reported`. It is that health, or `{"state": "failed", "error",
/// "failures", "next_try_at"}` when the owner reports that no worker runs the
/// reactor (CLOACINA-T-1736). When the report is stale, it is `{"state":
/// "stale", "reported_at", "last"}`. For a reactor that waits for an agent, it
/// also has `wait_reason`: the code and the text (CLOACINA-T-1795).
fn shown_health(
    reactor: &ReportedReactor,
    reported: &serde_json::Value,
    now: chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    let reported = reactor.failed_health().unwrap_or_else(|| reported.clone());
    let mut shown = if report_is_stale(reactor, now) {
        serde_json::json!({
            "state": "stale",
            "reported_at": reactor.reported_at.map(|at| at.to_rfc3339()),
            "last": reported,
        })
    } else {
        reported
    };
    if let (Some(why), Some(shown)) = (&reactor.wait_reason, shown.as_object_mut()) {
        shown.insert("wait_reason".to_string(), serde_json::json!(why));
    }
    shown
}

/// The reactor as the API shows it: from the report of the owner, or from its
/// spec with a health of `unassigned`, `starting` or `failed`. The owner agent, the
/// epoch and the time of the report come from the reactor's row.
fn reported_reactor_statuses(
    reactor: &ReportedReactor,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<ReactorStatus> {
    let owned = |mut status: ReactorStatus| {
        status.owner_agent_id = reactor.row.agent_id.clone();
        status.epoch = Some(reactor.row.epoch);
        status.reported_at = live_report(reactor)
            .and(reactor.reported_at)
            .map(|at| at.to_rfc3339());
        status
    };
    if let Some(report) = live_report(reactor)
        && !report.reactors.is_empty()
    {
        return report
            .reactors
            .iter()
            .cloned()
            .map(|mut status| {
                status.health = shown_health(reactor, &status.health, now);
                owned(status)
            })
            .collect();
    }
    let graphs: Vec<&cloacina::cloacina_workflow_plugin::GraphPackageMetadata> = reactor
        .spec
        .parts
        .iter()
        .filter_map(|p| p.graph.as_ref())
        .collect();
    let declared = reactor.spec.parts.iter().find_map(|p| p.reactor.as_ref());
    vec![owned(ReactorStatus {
        name: reactor.row.reactor_name.clone(),
        health: shown_health(reactor, &reactor.placeholder_health(), now),
        accumulators: reactor.spec.accumulator_names(),
        reaction_mode: declared
            .map(|r| r.reaction_mode.clone())
            .or_else(|| graphs.first().map(|g| g.reaction_mode.clone())),
        input_strategy: graphs.first().map(|g| g.input_strategy.clone()),
        bound_graphs: graphs.iter().map(|g| g.graph_name.clone()).collect(),
        paused: false,
        fires: 0,
        last_fired_at: None,
        owner_agent_id: None,
        epoch: None,
        reported_at: None,
    })]
}

fn reported_graphs(
    reactor: &ReportedReactor,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<GraphStatus> {
    if let Some(report) = live_report(reactor)
        && !report.graphs.is_empty()
    {
        return report
            .graphs
            .iter()
            .cloned()
            .map(|mut graph| {
                graph.health = shown_health(reactor, &graph.health, now);
                graph
            })
            .collect();
    }
    reactor
        .spec
        .parts
        .iter()
        .filter_map(|p| p.graph.as_ref())
        .map(|g| GraphStatus {
            name: g.graph_name.clone(),
            health: shown_health(reactor, &reactor.placeholder_health(), now),
            accumulators: g.accumulators.iter().map(|a| a.name.clone()).collect(),
            paused: false,
            topology: g
                .graph_data_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok()),
            reactor: Some(reactor.row.reactor_name.clone()),
            reaction_mode: Some(g.reaction_mode.clone()),
            input_strategy: Some(g.input_strategy.clone()),
            fires: 0,
            last_fired_at: None,
            source_package: None,
            graph_doc: None,
            node_docs: Vec::new(),
        })
        .collect()
}

fn reported_accumulators(
    reactor: &ReportedReactor,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<AccumulatorStatus> {
    let tenant = reactor.tenant().map(str::to_string);
    if let Some(report) = live_report(reactor)
        && !report.accumulators.is_empty()
    {
        let stale = report_is_stale(reactor, now);
        let failed = reactor.failed_health().is_some();
        return report
            .accumulators
            .iter()
            .cloned()
            .map(|mut a| {
                a.tenant_id = tenant.clone();
                if a.reactor.is_none() {
                    a.reactor = Some(reactor.row.reactor_name.clone());
                }
                if stale || failed {
                    a.status = shown_health(reactor, &a.status, now);
                    a.state = a.status["state"].as_str().map(str::to_string);
                }
                a
            })
            .collect();
    }
    let health = shown_health(reactor, &reactor.placeholder_health(), now);
    reactor
        .spec
        .accumulator_names()
        .into_iter()
        .map(|name| AccumulatorStatus {
            name,
            status: health.clone(),
            reactor: Some(reactor.row.reactor_name.clone()),
            tenant_id: tenant.clone(),
            state: health["state"].as_str().map(str::to_string),
            last_event_at: None,
            events_total: None,
            buffer_depth: None,
            buffer_capacity: None,
            error: None,
            operator_injects: 0,
            last_operator_inject_at: None,
        })
        .collect()
}

/// `GET /v1/health/graphs/{name}` for a graph whose reactor runs on an agent.
async fn runner_get_graph(
    state: &AppState,
    auth: &AuthenticatedKey,
    assigner: &ReactorAssigner,
    name: &str,
) -> axum::response::Response {
    let reactors = match visible_reactors(assigner, auth).await {
        Ok(reactors) => reactors,
        Err(e) => return e.into_response(),
    };
    let found = reactors.iter().find_map(|r| {
        reported_graphs(r, chrono::Utc::now())
            .into_iter()
            .find(|g| g.name == name)
            .map(|g| (r, g))
    });
    let Some((reactor, mut graph)) = found else {
        return ApiError::not_found("graph_not_found", format!("graph '{}' not found", name))
            .into_response();
    };
    // CLOACINA-T-0773: the package whose kept source defines the graph's nodes.
    if let Some(tenant) = reactor.tenant()
        && let Some(registry) = tenant_registry(state, tenant).await
    {
        let mut package = registry
            .find_package_for_surface("reactor", &reactor.row.reactor_name)
            .await
            .ok()
            .flatten();
        if package.is_none() {
            for accumulator in &graph.accumulators {
                if let Ok(Some(p)) = registry
                    .find_package_for_surface("accumulator", accumulator)
                    .await
                {
                    package = Some(p);
                    break;
                }
            }
        }
        graph.source_package = package;
        // CLOACINA-T-1531: the docs of the graph and of its nodes.
        (graph.graph_doc, graph.node_docs) = graph_docs(
            &registry,
            &graph.name,
            graph.reactor.as_deref(),
            &graph.accumulators,
        )
        .await;
    }
    Json(graph).into_response()
}

/// The docs of a graph and of its reactor and accumulators, from the metadata
/// documents of the registry. A registry error gives no docs: the docs are
/// for display, and the rest of the answer stands.
async fn graph_docs(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    graph_name: &str,
    reactor: Option<&str>,
    accumulators: &[String],
) -> (Option<String>, Vec<cloacina_api_types::GraphNodeDoc>) {
    match registry.graph_docs(graph_name, reactor, accumulators).await {
        Ok(docs) => docs,
        Err(e) => {
            warn!(graph = %graph_name, error = %e, "could not read the graph docs");
            (None, Vec::new())
        }
    }
}

/// `POST /v1/health/reactors/{name}/fire` for a reactor that runs on an agent.
/// The fire is an outbox row for the owner agent. With no owner, it waits for
/// one.
async fn runner_fire(
    state: &AppState,
    auth: &AuthenticatedKey,
    assigner: &ReactorAssigner,
    name: String,
    req: FireReactorRequest,
) -> axum::response::Response {
    use cloacina_api_types::reactor::ReactorCommand;
    let reactor = match runner_reactor(assigner, auth, &name).await {
        Ok(reactor) => reactor,
        // 403 for a reactor the key may not reach, as before.
        Err(_) => {
            return ApiError::forbidden(
                "reactor_op_denied",
                format!(
                    "operation {:?} not permitted on reactor '{}'",
                    req.mode, name
                ),
            )
            .into_response();
        }
    };
    // CLOACINA-T-0759: the declared type of each input.
    if matches!(req.mode, FireMode::FireWith)
        && !req.inputs.is_empty()
        && let Some(tenant) = reactor.tenant()
        && let Some(registry) = tenant_registry(state, tenant).await
        && let Ok(slots) = registry.find_surface_input_slots("reactor", &name).await
        && !slots.is_empty()
    {
        let provided: serde_json::Map<String, serde_json::Value> = req
            .inputs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let errors = validate_declared_params(&slots, Some(&provided));
        if !errors.is_empty() {
            return ApiError::bad_request(
                "reactor_input_invalid",
                format!("invalid reactor inputs: {}", errors.join("; ")),
            )
            .into_response();
        }
    }
    let (command, sources_injected) = match req.mode {
        FireMode::ForceFire => (ReactorCommand::ForceFire, Vec::new()),
        FireMode::FireWith => {
            if req.inputs.is_empty() {
                return ApiError::bad_request(
                    "empty_inputs",
                    "mode 'fire_with' requires a non-empty 'inputs' map",
                )
                .into_response();
            }
            let mut cache = std::collections::HashMap::new();
            for (source, value) in &req.inputs {
                match encode_boundary_input(value) {
                    Ok(boundary) => {
                        cache.insert(source.clone(), boundary);
                    }
                    Err(e) => {
                        return ApiError::bad_request(
                            "invalid_input",
                            format!("source '{}': {}", source, e),
                        )
                        .into_response();
                    }
                }
            }
            let mut sources: Vec<String> = cache.keys().cloned().collect();
            sources.sort();
            (ReactorCommand::FireWith { cache }, sources)
        }
    };
    match assigner.send_command(&reactor.row, &command).await {
        Ok(_) => {
            audit::log_reactor_manual_fire(
                &name,
                auth.key_id.into(),
                &auth.name,
                auth.tenant_id.as_deref(),
                if matches!(req.mode, FireMode::ForceFire) {
                    "force_fire"
                } else {
                    "fire_with"
                },
                &sources_injected,
            );
            Json(FireReactorResponse {
                reactor: name,
                mode: req.mode.into(),
                sources_injected,
            })
            .into_response()
        }
        Err(e) => ApiError::internal_logged("reactor fire failed", &e).into_response(),
    }
}

/// An inject into an accumulator of a reactor that runs on an agent
/// (CLOACINA-T-1320). The function looks for the accumulator in the caller's
/// own tenant only. The event becomes an outbox row for the owner agent of the
/// reactor. With no owner, it waits and goes to the next owner. `delivered` is
/// 1 when the reactor has an owner now, and 0 when the event waits.
async fn runner_inject(
    state: &AppState,
    auth: &AuthenticatedKey,
    assigner: &crate::reactor_assigner::ReactorAssigner,
    name: String,
    value: &serde_json::Value,
) -> axum::response::Response {
    use crate::reactor_assigner::EventRoute;
    let denied = || {
        ApiError::forbidden(
            "accumulator_access_denied",
            format!("not authorized for accumulator '{}'", name),
        )
        .into_response()
    };
    // A key of a tenant reaches that tenant's accumulators. A platform admin
    // key with no tenant reaches the one tenant that has the name. Any other
    // key with no tenant reaches none (CLOACINA-T-1053).
    if auth.tenant_id.is_none() && !auth.is_admin {
        return denied();
    }
    let tenant = match assigner
        .reactor_of_accumulator(auth.tenant_id.as_deref(), &name)
        .await
    {
        Ok(Some(row)) => row.tenant_id,
        Ok(None) => return denied(),
        Err(e) => return ApiError::bad_request("accumulator_ambiguous", e).into_response(),
    };
    // The declared type of the accumulator's input, as for an accumulator
    // in the server.
    if let Some(registry) = tenant_registry(state, &tenant).await
        && let Ok(Some(slot)) = registry.find_accumulator_input_slot(&name).await
        && let Some(err) = validate_value_against_schema(value, &slot.schema)
    {
        return ApiError::bad_request(
            "accumulator_input_invalid",
            format!("invalid event for accumulator '{}': {}", name, err),
        )
        .into_response();
    }
    let event = match serde_json::to_vec(value) {
        Ok(b) => b,
        Err(e) => {
            return ApiError::bad_request("invalid_input", format!("encode event: {}", e))
                .into_response();
        }
    };
    if let Some(refusal) = event_over_value_limit(&name, event.len(), assigner.limits()) {
        return refusal.into_response();
    }
    match assigner.route_event(Some(&tenant), &name, &event).await {
        Ok(route @ (EventRoute::Sent { .. } | EventRoute::Held { .. })) => {
            let delivered = usize::from(matches!(route, EventRoute::Sent { .. }));
            audit::log_accumulator_manual_inject(
                &name,
                auth.key_id.into(),
                &auth.name,
                auth.tenant_id.as_deref(),
                delivered,
            );
            Json(InjectAccumulatorResponse {
                accumulator: name,
                delivered,
            })
            .into_response()
        }
        // The same answer as for an accumulator the key may not reach.
        Ok(EventRoute::NoSuchAccumulator) => denied(),
        Err(e) => ApiError::internal_logged("accumulator inject failed", &e).into_response(),
    }
}

/// The refusal of an injected event over the value limit of a reactor: 413
/// `accumulator_event_too_large` (CLOACINA-T-1327). It applies on an agent or in
/// this process (CLOACINA-T-1380). The accumulator drops such an event; this
/// refusal tells the caller.
fn event_over_value_limit(
    accumulator: &str,
    bytes: usize,
    limits: cloacina::reactor::limits::ReactorLimits,
) -> Option<ApiError> {
    limits.value_is_over(bytes).then(|| {
        ApiError::new(
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            "accumulator_event_too_large",
            format!(
                "the event for accumulator '{}' is {} bytes; the limit is {} bytes \
                 (--reactor-value-max-bytes). Pass large data as a pointer",
                accumulator, bytes, limits.value_max_bytes
            ),
        )
    })
}

/// How long an inject waits for room in the channel of a full accumulator.
const INJECT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// POST /v1/health/accumulators/{name}/inject: pushes one typed event into a
/// running accumulator (CLOACINA-T-0753).
///
/// The REST surface for operators that matches the WS accumulator-push path.
/// The server serializes the typed JSON `event` to the boundary wire format.
/// The frames are the same as on the front-door accumulator socket. Thus operators
/// never make raw `Vec<u8>`.
///
/// Authorization uses the accumulator endpoint
/// policy, the same gate as the WS accumulator endpoint. The server writes an
/// audit record for each successful inject. It marks the inject
/// `operator_injected`, because the event does not come from the real source.
#[utoipa::path(
    post,
    path = "/v1/health/accumulators/{name}/inject",
    summary = "Push an event into an accumulator",
    description = "One typed JSON event; the server encodes it to the wire format of the accumulator. The policy of the accumulator decides who may push.",
    tag = "graphs",
    params(("name" = String, Path, description = "Accumulator name")),
    request_body = InjectAccumulatorRequest,
    responses(
        (status = 200, description = "Event injected", body = InjectAccumulatorResponse),
        (status = 400, description = "Invalid event payload. Codes: `accumulator_input_invalid`, `invalid_input`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission, or the policy of the accumulator does not allow the key. Codes: `insufficient_permissions`, `accumulator_access_denied`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Accumulator not found. Codes: `accumulator_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 413, description = "The event is over the value limit of a reactor. Codes: `accumulator_event_too_large`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 503, description = "The accumulator had no room for the event within 5 seconds, because its reactor is behind. The event is not taken: send it again later. Codes: `accumulator_full`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
// Cognitive complexity 36 (limit 25), 22 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn inject_accumulator(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(name): Path<String>,
    ApiJson(req): ApiJson<InjectAccumulatorRequest>,
) -> impl IntoResponse {
    // CLOACINA-T-1320: with the graph runner the accumulator is on an agent.
    if let Some(assigner) = crate::reactor_assigner::current() {
        return runner_inject(&state, &auth, &assigner, name, &req.event).await;
    }
    load_accumulator_if_missing(&state, &auth, &name).await;
    let ctx = key_context(&auth);

    // CLOACINA-T-0851: a FOREIGN accumulator (its reactor is owned by another
    // replica) has no local endpoint registration, so the local auth check
    // below fails CLOSED for it — observed live as a 403 at the non-owner
    // while the identical inject returned 200 at the owner. The foreign check
    // must therefore run FIRST, with its own equivalent authz: admins, or a
    // caller whose tenant matches the reactor's. A key with no tenant that is
    // not an admin matches no reactor (CLOACINA-T-1053). Redirect authorized callers
    // to the owner; everyone else falls through to the local check and gets
    // the same 403/404 they always got — the redirect must not become an
    // unauthenticated probe for which reactors exist where.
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
                    let location = format!(
                        "{}/v1/health/accumulators/{}/inject",
                        owner_addr.trim_end_matches('/'),
                        name
                    );
                    return axum::response::Response::builder()
                        .status(axum::http::StatusCode::TEMPORARY_REDIRECT)
                        .header(axum::http::header::LOCATION, location)
                        .body(axum::body::Body::empty())
                        .unwrap_or_else(|_| {
                            ApiError::internal("redirect construction failed").into_response()
                        });
                }
                // Mid-takeover (no address yet): the durable outbox keeps the
                // event from being lost; scoped to known-foreign only so a
                // typo'd name still 404s below.
                Ok(None) => {
                    let bytes = match serde_json::to_vec(&req.event) {
                        Ok(b) => b,
                        Err(e) => {
                            return ApiError::bad_request(
                                "invalid_input",
                                format!("encode event: {}", e),
                            )
                            .into_response();
                        }
                    };
                    match cloacina::reactor::routing::inject_event(
                        &state.endpoint_registry,
                        Some(&dal),
                        &name,
                        reactor_key.tenant_id.as_deref(),
                        bytes,
                    )
                    .await
                    {
                        Ok(_) => {
                            return Json(InjectAccumulatorResponse {
                                accumulator: name,
                                delivered: 0,
                            })
                            .into_response();
                        }
                        Err(_) => { /* fall through to the local path */ }
                    }
                }
                Err(e) => {
                    warn!("owner-address lookup failed for '{}': {}", name, e);
                }
            }
        }
    }

    // Endpoint authZ — same policy the WS accumulator endpoint enforces.
    if state
        .endpoint_registry
        .check_accumulator_auth(&name, &ctx)
        .await
        .is_err()
    {
        return ApiError::forbidden(
            "accumulator_access_denied",
            format!("not authorized for accumulator '{}'", name),
        )
        .into_response();
    }

    // CLOACINA-T-0759: validate the event against the accumulator's declared
    // boundary type (carried as a per-source slot in its graph/reactor surface).
    // Untyped/unknown accumulators accept free-form events; registry errors fail
    // open. CLOACINA-T-1247: in the registry of the caller's tenant.
    {
        let registry = match accumulator_tenant(&state, &auth, &name).await {
            Some(tenant) => tenant_registry(&state, &tenant).await,
            None => None,
        };
        if let Some(registry) = registry {
            match registry.find_accumulator_input_slot(&name).await {
                Ok(Some(slot)) => {
                    if let Some(err) = validate_value_against_schema(&req.event, &slot.schema) {
                        return ApiError::bad_request(
                            "accumulator_input_invalid",
                            format!("invalid event for accumulator '{}': {}", name, err),
                        )
                        .into_response();
                    }
                }
                Ok(None) => {}
                Err(e) => warn!(
                    "accumulator declared-slot lookup failed for '{}': {}",
                    name, e
                ),
            }
        }
    }

    // CLOACINA-T-0839: deliver RAW JSON bytes — the accumulator SOCKET contract
    // (what the WS producer path sends and what every accumulator runtime
    // decodes: state's serde_json::from_slice, batch's buffered events, and
    // passthrough — whose own emit adds the one boundary-frame wrap).
    // Pre-wrapping in the boundary frame here (the old behavior) double-encoded
    // through passthrough (the fires log showed undecodable `inputs: null`)
    // and made state/batch accumulators reject the event outright
    // ("deserialize error: expected value"). The frame encoding remains
    // correct for the reactor `fire_with` path, which feeds the boundary
    // CACHE, not an accumulator socket.
    let event = match serde_json::to_vec(&req.event) {
        Ok(b) => b,
        Err(e) => {
            return ApiError::bad_request("invalid_input", format!("encode event: {}", e))
                .into_response();
        }
    };
    // CLOACINA-T-1380: the same refusal as for a reactor on an agent.
    if let Some(refusal) =
        event_over_value_limit(&name, event.len(), state.graph_scheduler.limits())
    {
        return refusal.into_response();
    }

    // CLOACINA-T-0921: resolve `{name}` inside the caller's own tenant.
    let inject_scope = EndpointScope::from_key_context(&key_context(&auth));
    let send = state
        .endpoint_registry
        .send_to_accumulator_waiting(&name, inject_scope, event);
    // CLOACINA-T-1383: a send that the limit stops has sent nothing, so the
    // caller can send the event again.
    let Ok(sent) = tokio::time::timeout(INJECT_WAIT, send).await else {
        return ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "accumulator_full",
            format!(
                "accumulator '{name}' had no room for the event in {} seconds. Send the event again later",
                INJECT_WAIT.as_secs()
            ),
        )
        .into_response();
    };
    match sent {
        Ok(delivered) => {
            // CLOACINA-T-0776: count this as an operator inject (the REST endpoint
            // is the human path; the WS push is data-source feed and is excluded).
            state
                .endpoint_registry
                .note_accumulator_operator_inject(&name, inject_scope)
                .await;
            audit::log_accumulator_manual_inject(
                &name,
                auth.key_id.into(),
                &auth.name,
                auth.tenant_id.as_deref(),
                delivered,
            );
            Json(InjectAccumulatorResponse {
                accumulator: name,
                delivered,
            })
            .into_response()
        }
        // Not hosted here and NOT known-foreign — the foreign case (redirect /
        // outbox) is fully handled BEFORE the local auth check at the top of
        // this handler, because a foreign accumulator has no local policy and
        // the auth check fails closed for it. Reaching this arm therefore
        // means the accumulator is unknown everywhere we can see:
        // single-replica behaviour, byte-for-byte.
        Err(registry_err) => ApiError::not_found(
            "accumulator_not_found",
            format!("accumulator '{}' not available: {}", name, registry_err),
        )
        .into_response(),
    }
}

/// GET /v1/health/reactors/{name}/interface: the declared input interface of
/// the reactor (COLLIERY-I-0127 CLOACINA-T-0758). It gives the boundary slots per source
/// that an operator supplies to `fire_with`. Empty `slots` means that the
/// reactor declares no types and accepts free-form input. A UI reads it to
/// render a typed fire form. The same slots back the validation in
/// `fire_reactor`.
#[utoipa::path(
    get,
    path = "/v1/health/reactors/{name}/interface",
    summary = "Read the input interface of a reactor",
    description = "The typed slots of each source that `fire_with` takes. An empty `slots` list means the reactor takes free-form input.",
    tag = "graphs",
    params(("name" = String, Path, description = "Reactor name")),
    responses(
        (status = 200, description = "Declared reactor input interface", body = DeclaredSurface),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No loaded reactor of this name is visible to the caller. Codes: `reactor_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_reactor_interface(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    load_reactor_if_missing(&state, &auth, &name).await;
    // CLOACINA-T-1195: the tenant gate of the fires routes.
    if !reactor_visible(&state, &auth, &name).await {
        return ApiError::not_found("reactor_not_found", format!("reactor '{}' not found", name))
            .into_response();
    }
    // CLOACINA-T-1247: the slots of the caller's tenant.
    let registry = match reactor_tenant(&state, &auth, &name).await {
        Some(tenant) => tenant_registry(&state, &tenant).await,
        None => None,
    };
    let slots = match registry {
        Some(registry) => registry
            .find_surface_input_slots("reactor", &name)
            .await
            .unwrap_or_default(),
        None => Vec::new(),
    };
    Json(DeclaredSurface {
        kind: "reactor".to_string(),
        name,
        slots,
    })
    .into_response()
}

/// True when the caller can see an accumulator named `name`. Either the
/// caller's accumulator list holds it (the gate of
/// `GET /v1/health/accumulators`). Or it belongs to a reactor on another
/// replica that the caller can act for (the check of `inject_accumulator`).
/// CLOACINA-T-1195.
async fn accumulator_visible(state: &AppState, auth: &AuthenticatedKey, name: &str) -> bool {
    let ctx = key_context(auth);
    if state
        .endpoint_registry
        .list_accumulators_with_health_for_key(&ctx)
        .await
        .iter()
        .any(|(n, _, _)| n == name)
    {
        return true;
    }
    match state
        .graph_scheduler
        .foreign_reactor_for_accumulator(
            cloacina::TenantScope {
                tenant_id: ctx.tenant_id,
                is_admin: ctx.is_admin,
            },
            name,
        )
        .await
    {
        Some(reactor_key) => ctx.may_act_for(reactor_key.tenant_id.as_deref()),
        None => false,
    }
}

/// GET /v1/health/accumulators/{name}/interface: the declared input interface
/// of the accumulator (COLLIERY-I-0127 CLOACINA-T-0758). It gives the one boundary slot
/// that an operator supplies to `inject`. Empty `slots` means that the
/// accumulator declares no types. The same slot backs the validation in
/// `inject_accumulator`.
#[utoipa::path(
    get,
    path = "/v1/health/accumulators/{name}/interface",
    summary = "Read the input interface of an accumulator",
    description = "The typed slot that `inject` takes. An empty `slots` list means the accumulator takes free-form input.",
    tag = "graphs",
    params(("name" = String, Path, description = "Accumulator name")),
    responses(
        (status = 200, description = "Declared accumulator input interface", body = DeclaredSurface),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The role of the key lacks the permission. Codes: `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No loaded accumulator of this name is visible to the caller. Codes: `accumulator_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_accumulator_interface(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthenticatedKey>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    load_accumulator_if_missing(&state, &auth, &name).await;
    if !accumulator_visible(&state, &auth, &name).await {
        return ApiError::not_found(
            "accumulator_not_found",
            format!("accumulator '{}' not found", name),
        )
        .into_response();
    }
    // CLOACINA-T-1247: the slot of the caller's tenant.
    let registry = match accumulator_tenant(&state, &auth, &name).await {
        Some(tenant) => tenant_registry(&state, &tenant).await,
        None => None,
    };
    let slots = match registry {
        Some(registry) => registry
            .find_accumulator_input_slot(&name)
            .await
            .ok()
            .flatten()
            .map(|s| vec![s])
            .unwrap_or_default(),
        None => Vec::new(),
    };
    Json(DeclaredSurface {
        kind: "accumulator".to_string(),
        name,
        slots,
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(tenant: Option<&str>, is_admin: bool) -> AuthenticatedKey {
        AuthenticatedKey {
            key_id: uuid::Uuid::new_v4(),
            name: "t".into(),
            permissions: "read".into(),
            tenant_id: tenant.map(str::to_string),
            is_admin,
            max_priority: None,
            expires_at: None,
            renewed_from: None,
        }
    }

    /// CLOACINA-T-1327: the server refuses an injected event over the value limit.
    #[test]
    fn an_event_over_the_value_limit_is_refused_with_413() {
        use cloacina::reactor::limits::ReactorLimits;
        let limits = ReactorLimits::default();
        assert!(event_over_value_limit("orders", 8 * 1024, limits).is_none());
        let refusal = event_over_value_limit("orders", 8 * 1024 + 1, limits).unwrap();
        let response = refusal.into_response();
        assert_eq!(response.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
        let refusal = event_over_value_limit("orders", 9000, limits).unwrap();
        assert_eq!(refusal.code, "accumulator_event_too_large");
        assert!(
            refusal.message.contains("9000 bytes"),
            "{}",
            refusal.message
        );
        assert!(
            refusal.message.contains("8192 bytes"),
            "{}",
            refusal.message
        );
        assert!(event_over_value_limit("orders", usize::MAX, ReactorLimits::OFF).is_none());
    }

    /// CLOACINA-T-1247: the tenant whose declared slots a caller reads.
    #[test]
    fn surface_tenant_is_the_callers_tenant_or_the_one_tenant_of_the_name() {
        let both = [Some("acme".to_string()), Some("other".to_string())];
        let one = [Some("other".to_string())];
        // A tenant key reads its own tenant, whatever tenants have the name.
        assert_eq!(
            surface_tenant(&auth(Some("acme"), false), &one).as_deref(),
            Some("acme")
        );
        assert_eq!(surface_tenant(&auth(None, false), &one), None);
        // An admin reads the one tenant of the name, or its own tenant first.
        assert_eq!(
            surface_tenant(&auth(None, true), &one).as_deref(),
            Some("other")
        );
        assert_eq!(
            surface_tenant(&auth(Some("acme"), true), &both).as_deref(),
            Some("acme")
        );
        // A name in more than one tenant, or in none: no tenant.
        assert_eq!(surface_tenant(&auth(None, true), &both), None);
        assert_eq!(surface_tenant(&auth(None, true), &[]), None);
    }

    #[test]
    fn graph_visible_admin_sees_all() {
        let a = auth(None, true);
        assert!(graph_visible(&a, Some("acme")));
        assert!(graph_visible(&a, Some("other")));
        assert!(graph_visible(&a, None));
    }

    #[test]
    fn graph_visible_tenant_scoped() {
        let a = auth(Some("acme"), false);
        assert!(graph_visible(&a, Some("acme")));
        assert!(!graph_visible(&a, Some("other")));
        // CLOACINA-T-1053: `public` is another tenant, and a graph with no
        // tenant is not open to every tenant.
        assert!(!graph_visible(&a, Some("public")));
        assert!(!graph_visible(&a, None));
    }

    #[test]
    fn graph_visible_public_key_sees_public_graphs_only() {
        let a = auth(Some("public"), false);
        assert!(graph_visible(&a, Some("public")));
        assert!(!graph_visible(&a, Some("acme")));
        assert!(!graph_visible(&a, None));
    }

    /// CLOACINA-T-1053: the key that an OIDC `_` rule makes (no tenant, not an
    /// admin) sees no graph, whatever its role.
    #[test]
    fn graph_visible_no_tenant_non_admin_key_sees_nothing() {
        for role in ["read", "write", "admin"] {
            let mut a = auth(None, false);
            a.permissions = role.into();
            assert!(!graph_visible(&a, None));
            assert!(!graph_visible(&a, Some("acme")));
            assert!(!graph_visible(&a, Some("public")));
        }
    }

    /// The boundary frame of a typed input must give back the JSON that the FFI
    /// bridge reads. The bridge decodes it with bincode to `Vec<u8>`, then parses
    /// it as UTF-8 JSON. CLOACINA-T-0751.
    #[test]
    fn boundary_input_roundtrips_like_ffi_bridge() {
        let value = serde_json::json!({"symbol": "ABC", "price": 12.5, "live": true});
        let frame = encode_boundary_input(&value).expect("encode");

        // Mirror packaging_bridge::execute_graph_via_ffi.
        let original_bytes: Vec<u8> = bincode::deserialize(&frame).expect("bincode decode");
        let json_str = String::from_utf8(original_bytes).expect("utf8");
        let decoded: serde_json::Value = serde_json::from_str(&json_str).expect("json parse");

        assert_eq!(decoded, value);
    }

    // ── CLOACINA-T-1321: a reactor on an agent, from its row and its report ──

    use crate::reactor_assigner::ReportedReactor;
    use cloacina::reactor::host::ReactorSpec;
    use cloacina::reactor::report::{REPORT_STALE_AFTER, RunnerReport};
    use cloacina_service_dal::reactor_assignments::ReactorAssignment;

    /// A reactor `rx` of tenant `acme` at epoch 3. Its owner `owner` reported
    /// `age` ago that it runs, with 7 fires.
    fn reported(owner: Option<&str>, age: Option<std::time::Duration>) -> ReportedReactor {
        let live = serde_json::json!({"state": "live"});
        ReportedReactor {
            row: ReactorAssignment {
                tenant_id: "acme".to_string(),
                reactor_name: "rx".to_string(),
                spec: "{}".to_string(),
                agent_id: owner.map(str::to_string),
                epoch: 3,
                start_push_id: None,
                needs_placement: false,
            },
            wait_reason: None,
            spec: ReactorSpec::default(),
            report: age.map(|_| RunnerReport {
                reactors: vec![ReactorStatus {
                    name: "rx".to_string(),
                    health: live.clone(),
                    accumulators: vec!["alpha".to_string()],
                    reaction_mode: Some("when_any".to_string()),
                    input_strategy: Some("latest".to_string()),
                    bound_graphs: vec!["g".to_string()],
                    paused: false,
                    fires: 7,
                    last_fired_at: None,
                    owner_agent_id: None,
                    epoch: None,
                    reported_at: None,
                }],
                graphs: vec![GraphStatus {
                    name: "g".to_string(),
                    health: live.clone(),
                    accumulators: vec!["alpha".to_string()],
                    paused: false,
                    topology: None,
                    reactor: Some("rx".to_string()),
                    reaction_mode: None,
                    input_strategy: None,
                    fires: 7,
                    last_fired_at: None,
                    source_package: None,
                    graph_doc: None,
                    node_docs: Vec::new(),
                }],
                accumulators: vec![AccumulatorStatus {
                    name: "alpha".to_string(),
                    status: serde_json::json!("live"),
                    reactor: Some("rx".to_string()),
                    tenant_id: None,
                    state: Some("live".to_string()),
                    last_event_at: None,
                    events_total: Some(9),
                    buffer_depth: None,
                    buffer_capacity: None,
                    error: None,
                    operator_injects: 0,
                    last_operator_inject_at: None,
                }],
                ..RunnerReport::default()
            }),
            reported_at: age.map(|age| now() - age),
        }
    }

    fn now() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    #[test]
    fn the_reactor_list_names_the_owner_agent_the_epoch_and_the_time_of_the_report() {
        let fresh = reported(Some("agent-a"), Some(std::time::Duration::from_secs(5)));
        let listed = reported_reactor_statuses(&fresh, now());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].owner_agent_id.as_deref(), Some("agent-a"));
        assert_eq!(listed[0].epoch, Some(3));
        assert_eq!(
            listed[0].reported_at,
            Some((now() - std::time::Duration::from_secs(5)).to_rfc3339())
        );
        assert_eq!(listed[0].health, serde_json::json!({"state": "live"}));
        assert_eq!(listed[0].fires, 7);

        // An owner that has not reported yet: the owner and the epoch are
        // from the row.
        let starting = reported(Some("agent-a"), None);
        let listed = reported_reactor_statuses(&starting, now());
        assert_eq!(listed[0].health, serde_json::json!({"state": "starting"}));
        assert_eq!(listed[0].owner_agent_id.as_deref(), Some("agent-a"));
        assert_eq!(
            (listed[0].epoch, listed[0].reported_at.clone()),
            (Some(3), None)
        );

        // No owner: the epoch of the row, and no owner.
        let unassigned = reported(None, None);
        let listed = reported_reactor_statuses(&unassigned, now());
        assert_eq!(listed[0].health, serde_json::json!({"state": "unassigned"}));
        assert_eq!(
            (listed[0].owner_agent_id.clone(), listed[0].epoch),
            (None, Some(3))
        );
    }

    #[test]
    fn a_report_older_than_three_refreshes_shows_as_stale() {
        let second = std::time::Duration::from_secs(1);
        // At the limit the report still counts.
        let at_limit = reported(Some("agent-a"), Some(REPORT_STALE_AFTER));
        assert_eq!(
            reported_reactor_statuses(&at_limit, now())[0].health,
            serde_json::json!({"state": "live"})
        );

        let old = reported(Some("agent-a"), Some(REPORT_STALE_AFTER + second));
        let at = (now() - REPORT_STALE_AFTER - second).to_rfc3339();
        let stale = serde_json::json!({
            "state": "stale",
            "reported_at": at,
            "last": {"state": "live"},
        });
        let listed = reported_reactor_statuses(&old, now());
        assert_eq!(listed[0].health, stale);
        // What the last report said stays, with its time.
        assert_eq!(listed[0].fires, 7);
        assert_eq!(listed[0].reported_at.as_deref(), Some(at.as_str()));
        assert_eq!(listed[0].owner_agent_id.as_deref(), Some("agent-a"));

        // The graphs and the accumulators of the reactor show it too.
        assert_eq!(reported_graphs(&old, now())[0].health, stale);
        let accumulators = reported_accumulators(&old, now());
        assert_eq!(accumulators[0].state.as_deref(), Some("stale"));
        assert_eq!(accumulators[0].status["state"], "stale");
        assert_eq!(accumulators[0].status["last"], "live");
        assert_eq!(accumulators[0].events_total, Some(9));
        let fresh = reported(Some("agent-a"), Some(second));
        assert_eq!(
            reported_accumulators(&fresh, now())[0].state.as_deref(),
            Some("live")
        );
    }

    /// CLOACINA-T-1795: a reactor that waits for an agent shows the code and the
    /// text. This is also so while its owner runs the old version.
    #[test]
    fn a_reactor_that_waits_for_an_agent_shows_the_reason() {
        let why = cloacina_api_types::TaskWaitReason::new("platform", "no agent fits");
        let shown = serde_json::json!({"code": "platform", "message": "no agent fits"});
        for (mut reactor, state) in [
            (reported(None, None), "unassigned"),
            (
                reported(Some("agent-a"), Some(std::time::Duration::from_secs(1))),
                "live",
            ),
        ] {
            reactor.wait_reason = Some(why.clone());
            let health = serde_json::json!({"state": state, "wait_reason": shown});
            assert_eq!(reported_reactor_statuses(&reactor, now())[0].health, health);
            // The graphs come from the report of the owner, or from the spec.
            for graph in reported_graphs(&reactor, now()) {
                assert_eq!(graph.health, health);
            }
        }
    }

    /// CLOACINA-T-1736: the owner reports that no worker runs the reactor. The
    /// reactor, its graphs and its accumulators show `failed` with the reason,
    /// also when no worker has reported before. The counters stay.
    #[test]
    fn a_reactor_that_its_agent_cannot_run_shows_the_reason() {
        use cloacina::reactor::report::RunnerFailure;
        let second = std::time::Duration::from_secs(1);
        let failure = RunnerFailure {
            error: "the import failed".to_string(),
            failures: 3,
            next_try_at: "2027-01-15T08:00:04+00:00".to_string(),
        };
        let failed = serde_json::json!({
            "state": "failed",
            "error": "the import failed",
            "failures": 3,
            "next_try_at": "2027-01-15T08:00:04+00:00",
        });

        let mut ran_before = reported(Some("agent-a"), Some(second));
        ran_before.report.as_mut().unwrap().failure = Some(failure.clone());
        let listed = reported_reactor_statuses(&ran_before, now());
        assert_eq!((&listed[0].health, listed[0].fires), (&failed, 7));
        assert_eq!(reported_graphs(&ran_before, now())[0].health, failed);
        let accumulators = reported_accumulators(&ran_before, now());
        assert_eq!(accumulators[0].status, failed);
        assert_eq!(accumulators[0].state.as_deref(), Some("failed"));

        let mut never_ran = reported(Some("agent-a"), Some(second));
        never_ran.report = Some(RunnerReport {
            failure: Some(failure),
            ..RunnerReport::default()
        });
        assert_eq!(
            reported_reactor_statuses(&never_ran, now())[0].health,
            failed
        );

        // An old report of a failure is stale, and an owner that is gone does
        // not count.
        never_ran.reported_at = Some(now() - REPORT_STALE_AFTER - second);
        let stale = &reported_reactor_statuses(&never_ran, now())[0].health;
        assert_eq!(
            (&stale["state"], &stale["last"]),
            (&"stale".into(), &failed)
        );
        never_ran.row.agent_id = None;
        assert_eq!(
            reported_reactor_statuses(&never_ran, now())[0].health,
            serde_json::json!({"state": "unassigned"})
        );
    }

    /// With no owner, the API does not show the report of the old agent,
    /// also when the report is old. The reactor is `unassigned`, not `stale`.
    #[test]
    fn a_reactor_with_no_owner_is_unassigned_whatever_its_last_report() {
        let gone = reported(None, Some(REPORT_STALE_AFTER * 10));
        let listed = reported_reactor_statuses(&gone, now());
        assert_eq!(listed[0].health, serde_json::json!({"state": "unassigned"}));
        assert_eq!((listed[0].fires, listed[0].reported_at.clone()), (0, None));
    }
}
