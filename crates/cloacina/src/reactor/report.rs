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

//! What a graph runner says of the reactors it runs (CLOACINA-T-1321).
//!
//! With the graph runner, the reactors of a server run on agents. So the
//! server cannot read their health, counters and state from its own
//! scheduler. The worker of the runner builds a [`RunnerReport`] from its
//! scheduler and its endpoint registry. The report has the shapes of the
//! reactor API, and the agent sends it to the server. The server keeps the
//! last report of each reactor and answers the API from it.

use std::collections::HashMap;

use cloacina_api_types::{AccumulatorStatus, GraphStatus, ReactorFire, ReactorStatus};
use serde::{Deserialize, Serialize};

use crate::computation_graph::scheduler::ComputationGraphScheduler;
use crate::reactor::endpoints::{EndpointRegistry, EndpointScope};

/// How many of a reactor's last fires a report carries.
pub(crate) const REPORTED_FIRES: usize = 20;

/// A worker writes its report again after this long, also when nothing
/// changed. A worker writes a changed report sooner.
pub const REPORT_REFRESH: std::time::Duration = std::time::Duration::from_secs(30);

/// The server shows a report older than this as stale: three refresh
/// intervals. One lost refresh (for example, the socket of the agent closed)
/// does not make a report stale. Two lost refreshes in a row do.
pub const REPORT_STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(90);

/// The reactors, graphs and accumulators of one runner, as the reactor API
/// shows them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunnerReport {
    /// The status of each reactor of the runner.
    pub reactors: Vec<ReactorStatus>,
    /// The status of each graph of the runner.
    pub graphs: Vec<GraphStatus>,
    /// The status of each accumulator of the runner.
    pub accumulators: Vec<AccumulatorStatus>,
    /// By reactor name: its last fires, the newest first.
    #[serde(default)]
    pub fires: HashMap<String, Vec<ReactorFire>>,
    /// By reactor name: its fires in each of the last 60 minutes.
    #[serde(default)]
    pub timeseries: HashMap<String, Vec<u32>>,
    /// By reactor name: the last value of each source, as JSON text.
    #[serde(default)]
    pub state: HashMap<String, HashMap<String, String>>,
    /// Why the runner does not run now (CLOACINA-T-1736). The agent sets it
    /// when a worker ended, until the next worker reports. The other fields
    /// are then those of the last worker that reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<RunnerFailure>,
}

/// The most bytes of the reason in a [`RunnerFailure`]. The log of the agent
/// has the full text.
const FAILURE_ERROR_MAX: usize = 4 * 1024;

/// Why a runner does not run, and when its agent tries again
/// (CLOACINA-T-1736).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerFailure {
    /// The reason that the last worker ended or did not start.
    pub error: String,
    /// How many workers failed in a row.
    pub failures: u32,
    /// RFC 3339 time of the next try.
    pub next_try_at: String,
}

impl RunnerFailure {
    /// A failure of now, with the next try after `wait`.
    pub fn new(error: &str, failures: u32, wait: std::time::Duration) -> Self {
        let mut end = error.len().min(FAILURE_ERROR_MAX);
        while !error.is_char_boundary(end) {
            end -= 1;
        }
        RunnerFailure {
            error: error[..end].to_string(),
            failures,
            next_try_at: (chrono::Utc::now() + wait).to_rfc3339(),
        }
    }

    /// The health that the reactor API shows: `{"state": "failed", "error",
    /// "failures", "next_try_at"}`.
    pub fn health(&self) -> serde_json::Value {
        serde_json::json!({
            "state": "failed",
            "error": self.error,
            "failures": self.failures,
            "next_try_at": self.next_try_at,
        })
    }
}

impl RunnerReport {
    /// Shows every reactor of the report as degraded, with the size of the
    /// checkpoint that the worker did not send and its largest accumulators
    /// (CLOACINA-T-1327). See [`health_over_checkpoint_max`].
    pub fn mark_checkpoint_over_max(&mut self, over: &crate::reactor::limits::CheckpointOverMax) {
        for reactor in &mut self.reactors {
            reactor.health = health_over_checkpoint_max(&reactor.health, over);
        }
    }
}

/// The health that the reactor API shows for a reactor whose state is over
/// the checkpoint maximum (CLOACINA-T-1327). The host did not store that
/// state. The rule applies on an agent and in process (CLOACINA-T-1380).
/// The reactor continues to run, but the host keeps nothing that the reactor
/// holds after its last stored state. `health` is its health without the
/// limit. The result is `{"state": "degraded", "disconnected": [..],
/// "checkpoint_over_max": {"bytes", "max_bytes", "largest_accumulators":
/// [{"name", "bytes"}]}}`.
pub fn health_over_checkpoint_max(
    health: &serde_json::Value,
    over: &crate::reactor::limits::CheckpointOverMax,
) -> serde_json::Value {
    let disconnected = health
        .get("disconnected")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    serde_json::json!({
        "state": "degraded",
        "disconnected": disconnected,
        "checkpoint_over_max": over,
    })
}

fn rfc3339(unix_ms: i64) -> Option<String> {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(unix_ms).map(|dt| dt.to_rfc3339())
}

fn health_json(
    health: Option<&crate::reactor::runtime::ReactorHealth>,
    running: bool,
) -> serde_json::Value {
    health
        .map(|h| serde_json::to_value(h).unwrap_or(serde_json::json!("unknown")))
        .unwrap_or(serde_json::json!({"state": if running { "running" } else { "stopped" }}))
}

/// Builds the report of everything that `scheduler` runs. `tenant` is the tenant
/// of the runner's reactors.
pub async fn runner_report(
    scheduler: &ComputationGraphScheduler,
    registry: &EndpointRegistry,
    tenant: Option<&str>,
) -> RunnerReport {
    let scope = EndpointScope::of(tenant);
    let mut report = RunnerReport::default();

    // CLOACINA-T-1400: by reactor name, the count and the time of the last
    // fire that were read with the reactor's list of fires.
    let mut counted: HashMap<String, (u64, Option<i64>)> = HashMap::new();

    for mut r in scheduler.list_reactors().await {
        if let Some(handle) = registry.get_reactor_handle(&r.name, scope).await {
            // One read gives the count and the fires. With two reads, a
            // fire between them is in the list and not in the count.
            let snapshot = handle.stats.snapshot(REPORTED_FIRES);
            r.fires = snapshot.fires;
            r.last_fire_unix_ms = snapshot.last_fire_unix_ms;
            counted.insert(r.name.clone(), (r.fires, r.last_fire_unix_ms));
            report.fires.insert(
                r.name.clone(),
                snapshot
                    .recent
                    .into_iter()
                    .map(|f| ReactorFire {
                        fired_at: rfc3339(f.fired_at_ms).unwrap_or_default(),
                        ok: f.ok,
                        error: f.error,
                        duration_ms: f.duration_ms,
                        inputs: f.inputs,
                        outputs: f.outputs,
                        manual: f.manual,
                    })
                    .collect(),
            );
            report
                .timeseries
                .insert(r.name.clone(), handle.stats.fire_timeseries());
            report
                .state
                .insert(r.name.clone(), handle.get_state().await);
        }
        report.reactors.push(ReactorStatus {
            health: health_json(r.health.as_ref(), r.running),
            name: r.name,
            accumulators: r.accumulators,
            reaction_mode: Some(r.reaction_mode),
            input_strategy: Some(r.input_strategy),
            bound_graphs: r.bound_graphs,
            paused: r.paused,
            fires: r.fires,
            last_fired_at: r.last_fire_unix_ms.and_then(rfc3339),
            // The server fills these from the reactor's row.
            owner_agent_id: None,
            epoch: None,
            reported_at: None,
        });
    }

    for mut g in scheduler.list_graphs().await {
        // A graph shows the count of its reactor: the same one.
        if let Some((fires, last)) = g.reactor.as_deref().and_then(|r| counted.get(r)) {
            g.fires = *fires;
            g.last_fire_unix_ms = *last;
        }
        report.graphs.push(GraphStatus {
            health: health_json(g.health.as_ref(), g.running),
            name: g.name,
            accumulators: g.accumulators,
            paused: g.paused,
            topology: g
                .topology
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok()),
            reactor: g.reactor,
            reaction_mode: Some(g.reaction_mode),
            input_strategy: Some(g.input_strategy),
            fires: g.fires,
            last_fired_at: g.last_fire_unix_ms.and_then(rfc3339),
            source_package: None,
            graph_doc: None,
            node_docs: Vec::new(),
        });
    }

    for (name, health, freshness) in registry.list_accumulators_with_health().await {
        let descriptor = registry.accumulator_descriptor(&name, scope).await;
        report.accumulators.push(AccumulatorStatus {
            state: Some(health.to_string()),
            status: serde_json::to_value(&health).unwrap_or(serde_json::Value::Null),
            reactor: descriptor.as_ref().map(|d| d.reactor.clone()),
            tenant_id: descriptor.and_then(|d| d.tenant_id),
            last_event_at: freshness
                .as_ref()
                .and_then(|f| f.last_event_ms())
                .and_then(rfc3339),
            events_total: freshness.as_ref().map(|f| f.events_total()),
            buffer_depth: freshness.as_ref().and_then(|f| f.buffer_depth()),
            buffer_capacity: freshness.as_ref().and_then(|f| f.buffer_capacity()),
            error: None,
            operator_injects: 0,
            last_operator_inject_at: None,
            name,
        });
    }
    report.reactors.sort_by(|a, b| a.name.cmp(&b.name));
    report.graphs.sort_by(|a, b| a.name.cmp(&b.name));
    report.accumulators.sort_by(|a, b| a.name.cmp(&b.name));
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reactor::limits::{AccumulatorBytes, CheckpointOverMax};

    fn reactor(health: serde_json::Value) -> ReactorStatus {
        ReactorStatus {
            name: "rx".to_string(),
            health,
            accumulators: Vec::new(),
            reaction_mode: None,
            input_strategy: None,
            bound_graphs: Vec::new(),
            paused: false,
            fires: 0,
            last_fired_at: None,
            owner_agent_id: None,
            epoch: None,
            reported_at: None,
        }
    }

    /// CLOACINA-T-1327: a reactor with a checkpoint that the worker did not
    /// send shows as degraded, with the size and the largest accumulators.
    #[test]
    fn a_checkpoint_over_the_maximum_shows_as_degraded_with_its_size() {
        let mut report = RunnerReport {
            reactors: vec![
                reactor(serde_json::json!({"state": "live"})),
                reactor(serde_json::json!({"state": "degraded", "disconnected": ["a"]})),
            ],
            ..RunnerReport::default()
        };
        report.mark_checkpoint_over_max(&CheckpointOverMax {
            bytes: 300_000,
            max_bytes: 262_144,
            largest_accumulators: vec![AccumulatorBytes {
                name: "big".to_string(),
                bytes: 299_000,
            }],
        });
        assert_eq!(
            report.reactors[0].health,
            serde_json::json!({
                "state": "degraded",
                "disconnected": [],
                "checkpoint_over_max": {
                    "bytes": 300_000,
                    "max_bytes": 262_144,
                    "largest_accumulators": [{"name": "big", "bytes": 299_000}],
                },
            })
        );
        assert_eq!(
            report.reactors[1].health["disconnected"],
            serde_json::json!(["a"])
        );
        // The health still reads as a reactor health.
        let health: crate::reactor::runtime::ReactorHealth =
            serde_json::from_value(report.reactors[0].health.clone()).unwrap();
        assert_eq!(health.as_state_label(), "degraded");
    }
}
