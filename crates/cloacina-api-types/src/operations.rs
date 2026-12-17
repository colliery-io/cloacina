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

//! Operational metrics event.
//!
//! A single snapshot of the health of the server itself. It holds the server
//! liveness and readiness, the builds, the agent fleet and the registry
//! reconciler. The server pushes it to the Operations UI over the WS
//! substrate. It is a direct in-memory publish, not the durable outbox: only
//! the latest snapshot counts. It replaces the REST pollers of each tile
//! (about 5s).

use serde::{Deserialize, Serialize};

use crate::compiler::CompilerStatus;
use crate::fleet::AgentInfo;

/// One operational-metrics snapshot. The `payload` of an `ops_metrics` push
/// frame on the substrate.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct OpsMetricsEvent {
    /// Server liveness + readiness (the `/health` + `/ready` rollup).
    pub server: ServerHealthLite,
    /// Status of the builds (same shape as `GET /v1/compiler/status`).
    pub compiler: CompilerStatus,
    /// Roster of the agent fleet (same shape as `GET /v1/agents`).
    pub fleet: Vec<AgentInfo>,
    /// Registry reconciler / package-availability status.
    pub reconciler: ReconcilerStatus,
    /// RFC 3339 timestamp of this snapshot.
    pub ts: String,
}

/// Server liveness and health summary for the operations UI. It tells more
/// than the LB probes. `GET /ready` itself is platform-scoped: it checks only
/// that the DB is reachable. This event also adds crashed computation graphs,
/// for information.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ServerHealthLite {
    /// The process is up. It is always true when this event arrives, but the
    /// UI gets it as a field.
    pub alive: bool,
    /// DB pool reachable and no crashed computation graphs (in this view).
    pub ready: bool,
    /// Why not ready, when `ready == false`.
    pub reason: Option<String>,
    /// Where this server runs tasks (CLOACINA-T-1566). `true`: in its own
    /// process, on the in-process executor, so a tenant needs no agent.
    /// `false`: on the agent fleet, so with no agent each task waits. A
    /// server from before this field sends no value: `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks_run_in_process: Option<bool>,
}

/// Registry reconciler status. v1 reports package availability from the DB:
/// how many packages built with success (available to load), and how many
/// failed to build. It also gives the time of the last successful build.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ReconcilerStatus {
    /// Coarse status: `"ok"` (no build failures) or `"errors"`.
    pub status: String,
    /// Packages with a successful, non-superseded build — available to load.
    pub built: u64,
    /// Packages whose latest build failed.
    pub failed: u64,
    /// RFC 3339 timestamp of the most recent successful build, if any.
    pub last_built_at: Option<String>,
}
