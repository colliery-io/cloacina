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

//! The start phases of the server. [`crate::run`] calls one function of
//! these modules for each phase, in a fixed order.

use cloacina::database::Database;

pub(crate) mod actuator;
pub(crate) mod auth;
pub(crate) mod control_loop;
pub(crate) mod database;
pub(crate) mod fleet;
pub(crate) mod loops;
pub(crate) mod metrics;
pub(crate) mod reactive;
pub(crate) mod serve;
pub(crate) mod settings;
pub(crate) mod state;
pub(crate) mod telemetry;

/// The target of each log line of the start phases: `cloacina_server`, the
/// crate root. Log filters and log queries on that target find these lines.
pub(crate) const LOG_TARGET: &str = "cloacina_server";

/// What the first start phases made, for the phases that follow.
/// [`crate::run`] keeps it until the server stops. It holds the shutdown
/// sender of the background loops.
pub(crate) struct Core {
    /// Where the work of this server runs.
    pub(crate) plan: database::ExecutorPlan,
    /// The handle of the Prometheus recorder.
    pub(crate) metrics_handle: metrics_exporter_prometheus::PrometheusHandle,
    /// The admin pool: the global tables.
    pub(crate) admin_database: Database,
    /// The graph scheduler and the tenant pools.
    pub(crate) reactive: reactive::Reactive,
    /// The delivery substrate and the shutdown channel of the loops.
    pub(crate) substrate: reactive::Substrate,
    /// The fleet roster and the result coordinator.
    pub(crate) roster: fleet::FleetRoster,
}
