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

//! Computation-graph health endpoint types.

use serde::{Deserialize, Serialize};

/// One row in `GET /v1/health/accumulators`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AccumulatorStatus {
    /// The name of the accumulator.
    pub name: String,
    /// Accumulator health, as the endpoint registry reports it. Free-form
    /// JSON for now; a later contract revision gives it a structure.
    pub status: serde_json::Value,
    /// The reactor (graph) that this accumulator feeds. The graph registers
    /// it when it loads. `None` for older runtimes that did not register the
    /// descriptor. It shows an operator what a push to
    /// `/v1/ws/accumulator/{name}` drives.
    #[serde(default)]
    pub reactor: Option<String>,
    /// The tenant of the accumulator, or `None` for an untagged single-tenant
    /// graph.
    #[serde(default)]
    pub tenant_id: Option<String>,
    /// Health state label (`live`/`socket_only`/`disconnected`/…).
    /// It is the same as the `state` inside `status`, as a typed field for
    /// the UI.
    #[serde(default)]
    pub state: Option<String>,
    /// Wall-clock time of the last boundary that this accumulator emitted
    /// (RFC3339). `None` if it has not emitted one yet, or if the runtime is
    /// older than freshness tracking.
    #[serde(default)]
    pub last_event_at: Option<String>,
    /// Total boundaries emitted since load (monotonic). `None` when the
    /// runtime does not track them.
    #[serde(default)]
    pub events_total: Option<u64>,
    /// Count of buffered events, for the kinds that buffer: batch (events
    /// that wait for a flush) and state (window entries). `None` for kinds
    /// with no buffer (passthrough/stream/polling). Also `None` for a runtime
    /// that is older than the gauge.
    #[serde(default)]
    pub buffer_depth: Option<u64>,
    /// Declared buffer capacity of the bounded kinds: state `capacity = N`,
    /// batch `max_buffer_size`. `None` when the buffer has no bound, or for
    /// another kind. The UI shows `buffer_depth/buffer_capacity` as fill.
    #[serde(default)]
    pub buffer_capacity: Option<u64>,
    /// Details of the fault when the source is not healthy (e.g. a connection
    /// error).
    #[serde(default)]
    pub error: Option<String>,
    /// Number of operator injects into this accumulator since load. These
    /// are manual interventions through the REST/WS inject paths. `0` when
    /// no operator injected. The UI marks such an accumulator with a "manual"
    /// pill.
    #[serde(default)]
    pub operator_injects: u64,
    /// RFC 3339 time of the last operator inject, or `None` if never.
    #[serde(default)]
    pub last_operator_inject_at: Option<String>,
}

/// One row in `GET /v1/health/reactors`. This view starts from the reactor.
/// A reactor stands alone: a graph binds to a reactor, not the reverse. Thus a
/// reactor with no bound graph shows here, but not in `GET /v1/health/graphs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ReactorStatus {
    /// The name of the reactor.
    pub name: String,
    /// Reactor health snapshot; `{"state": "running" | "stopped"}` when no
    /// detailed health is available. Free-form JSON, like `GraphStatus`.
    ///
    /// For a reactor on an agent, the server also gives four more states.
    /// `unassigned`: the reactor has no owner. `starting`: the owner has not
    /// reported yet. `failed`: the owner cannot run it. `stale`: the last
    /// report is older than 90 seconds. With `failed`, `error` has the
    /// reason, `failures` the number of failures in a row and `next_try_at`
    /// the time of the next try.
    pub health: serde_json::Value,
    /// Accumulators this reactor consumes (its inputs).
    pub accumulators: Vec<String>,
    /// Firing criteria: `"when_any"` | `"when_all"`.
    #[serde(default)]
    pub reaction_mode: Option<String>,
    /// Input strategy: `"latest"` | `"sequential"`.
    #[serde(default)]
    pub input_strategy: Option<String>,
    /// Graphs bound to this reactor; empty when the reactor has no graph yet.
    #[serde(default)]
    pub bound_graphs: Vec<String>,
    /// Pause state of the reactor.
    pub paused: bool,
    /// Total fires since load (the live fire counter of the reactor).
    #[serde(default)]
    pub fires: u64,
    /// RFC 3339 timestamp of the last fire; `null` if it has not fired yet.
    #[serde(default)]
    pub last_fired_at: Option<String>,
    /// The agent that runs the reactor now: its owner. `null` when the
    /// reactor has no owner (its health is then `unassigned`), and when the
    /// reactor runs in the server process.
    #[serde(default)]
    pub owner_agent_id: Option<String>,
    /// The epoch of the reactor: it rises by one each time the server gives
    /// the reactor to an agent. `null` when the reactor runs in the server
    /// process.
    #[serde(default)]
    pub epoch: Option<i64>,
    /// RFC 3339 time at which the server stored the last report of the
    /// owner. `null` when the owner has sent none, and when the reactor runs
    /// in the server process. A report older than 90 seconds is stale: the
    /// health is then `{"state": "stale", "reported_at", "last"}`, where
    /// `last` is the health of that report.
    #[serde(default)]
    pub reported_at: Option<String>,
}

/// One recorded reactor fire: a row in
/// `GET /v1/health/reactors/{name}/fires`. It shows the outcome and the
/// duration of each fire, not only a count.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ReactorFire {
    /// RFC 3339 time the fire completed.
    pub fired_at: String,
    /// Whether the traversal completed (`false` = it failed with an error).
    pub ok: bool,
    /// Error detail for a failed fire.
    #[serde(default)]
    pub error: Option<String>,
    /// Wall-clock time of the traversal of this fire, in milliseconds.
    pub duration_ms: u64,
    /// Input boundary values that caused this fire: source name → value.
    /// This is the I/O history of the graph, so a fire shows more than
    /// "ran in 0ms".
    #[serde(default)]
    pub inputs: std::collections::HashMap<String, serde_json::Value>,
    /// Terminal outputs that the graph produced for this fire, as JSON.
    /// Empty when the executor cannot serialize them (e.g. the Python reactor
    /// path), or for a failed fire.
    #[serde(default)]
    pub outputs: Vec<serde_json::Value>,
    /// Whether an operator caused this fire by hand (`force_fire`/`fire_with`).
    /// Otherwise the criteria of the reactor caused it from real boundary
    /// events. The UI marks a manual fire with a "manual" pill.
    #[serde(default)]
    pub manual: bool,
}

/// `GET /v1/health/reactors/{name}/fires/timeseries`: fire counts per minute
/// for the last 60 minutes, oldest → newest. A minute with no fire has 0.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ReactorFireTimeseries {
    /// 60 fire counts, one for each minute, oldest first. The last entry is
    /// the current minute.
    pub buckets: Vec<u32>,
}

/// One row in `GET /v1/health/graphs`, and the `GET /v1/health/graphs/{name}`
/// response body.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GraphStatus {
    /// The name of the computation graph.
    pub name: String,
    /// Graph health snapshot; `{"state": "running" | "stopped"}` when no
    /// detailed health is available. Free-form JSON for now.
    pub health: serde_json::Value,
    /// Names of the accumulators that feed this graph.
    pub accumulators: Vec<String>,
    /// Pause state of the reactor of the graph.
    pub paused: bool,
    /// Node/edge topology of the computation graph, to draw its DAG shape.
    /// `None` for a graph that is older than topology emission.
    #[serde(default)]
    pub topology: Option<GraphTopology>,
    /// Name of the reactor that this graph binds to (the trigger that fires
    /// it).
    #[serde(default)]
    pub reactor: Option<String>,
    /// Reaction mode of the bound reactor: `"when_any"` | `"when_all"`.
    #[serde(default)]
    pub reaction_mode: Option<String>,
    /// Input strategy of the bound reactor: `"latest"` | `"sequential"`.
    #[serde(default)]
    pub input_strategy: Option<String>,
    /// Total graph fires since load: the live fire counter of the reactor.
    /// The UI gets the recent throughput from the change between two
    /// polls.
    #[serde(default)]
    pub fires: u64,
    /// RFC 3339 timestamp of the last graph fire; `null` if it has not fired
    /// yet.
    #[serde(default)]
    pub last_fired_at: Option<String>,
    /// The package whose kept source defines the nodes and the reactor of
    /// this graph. The UI fetches the source with
    /// `GET /workflows/{package}/source` and shows the node code. `None` when
    /// the server cannot find the package (e.g. a graph with no typed
    /// surface). Only the detail endpoint of one graph sets it; the list
    /// leaves it `None`.
    #[serde(default)]
    pub source_package: Option<String>,
    /// The author's doc of the graph, in markdown: the doc comment or
    /// docstring that the build reads from the package source. `None` when
    /// the graph has no doc, or a build before graph docs made its package.
    /// Only the detail endpoint of one graph sets it.
    #[serde(default)]
    pub graph_doc: Option<String>,
    /// The docs of the reactor and the accumulators of this graph, for each
    /// one that has a doc. Only the detail endpoint of one graph sets it.
    #[serde(default)]
    pub node_docs: Vec<GraphNodeDoc>,
}

/// The kind of a documented graph node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum GraphNodeKind {
    /// The reactor of the graph.
    Reactor,
    /// An accumulator of the graph.
    Accumulator,
}

/// The doc of one reactor or accumulator, split as a task doc is: `what`
/// and `why`, each in markdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GraphNodeDoc {
    /// The kind of the node: reactor or accumulator.
    pub kind: GraphNodeKind,
    /// The name of the reactor or accumulator.
    pub name: String,
    /// The "what": a summary of the node. `None` when the doc has none.
    #[serde(default)]
    pub doc_what: Option<String>,
    /// The "why": the reason for the node. `None` when the doc has none.
    #[serde(default)]
    pub doc_why: Option<String>,
}

/// Node/edge topology of a computation graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GraphTopology {
    /// The compute nodes of the graph.
    pub nodes: Vec<GraphTopologyNode>,
    /// The edges between the nodes.
    pub edges: Vec<GraphTopologyEdge>,
}

/// One compute node in a computation graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GraphTopologyNode {
    /// Node id (the compute function name).
    pub id: String,
    /// Names of the accumulators that this node reads from the input cache
    /// (entry nodes).
    #[serde(default)]
    pub inputs: Vec<String>,
}

/// One directed edge in a computation graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GraphTopologyEdge {
    /// The id of the node at the start of the edge.
    pub from: String,
    /// The id of the node at the end of the edge.
    pub to: String,
    /// Label of the routing variant of a conditional edge; `None` for a
    /// linear edge.
    #[serde(default)]
    pub label: Option<String>,
}
