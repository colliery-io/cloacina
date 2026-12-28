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

//! The meeting point between [`crate::fleet_executor::FleetExecutor`] and the
//! agent's `POST /v1/agent/result` handler (CLOACINA-T-0633).
//!
//! `FleetExecutor::execute` is an async call. It must block until the agent
//! reports back. But the agent's result arrives on a different HTTP request,
//! which `routes::agent::report_result` handles. The two meet here.
//!
//! Before the executor adds the work packet to the outbox, it calls
//! [`FleetCoordinator::register_dispatch`] to get a oneshot receiver. Then it
//! awaits the receiver. The result handler calls [`FleetCoordinator::accept`]
//! to send the result through.
//!
//! Each replica keeps its waits in an in-memory `Mutex<HashMap>`. An agent
//! posts its report to the replica that the Service selects. Thus a report can
//! get to a replica that did not dispatch the task (CLOACINA-T-1015).
//! [`FleetCoordinator::accept`] is the entry point of the result handler. It
//! gives the report to a local wait, or stores it in the `fleet_result_inbox`
//! table.
//!
//! Each replica runs [`run_result_inbox`]. On a `NOTIFY` and on a slow tick,
//! it takes the stored reports that its own waits accept
//! (`FleetCoordinator::collect_stored`). It deletes the reports that no
//! replica took.
//!
//! The rules of CLOACINA-A-0016 and CLOACINA-A-0017 apply on both paths:
//! - a report resolves only its own dispatch;
//! - the executor that holds the claim does the terminal write;
//! - a report that no wait takes changes no state.
//!
//! A wait also knows where its packet went (CLOACINA-T-1050): the tenant, the
//! agent and the outbox row. A report resolves the wait only when
//! [`DispatchTarget::check_report`] accepts it. The result route gives a
//! [`CheckedReport`]: the report, plus the tenant of the agent row that the
//! route checked the caller key against. A stored report holds both. Thus the
//! replica that takes it runs the same check as for a local report.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cloacina::dal::DAL;
use cloacina::database::universal_types::{UniversalTimestamp, UniversalUuid};
use cloacina::delivery::WakeHandle;
use cloacina::error::ValidationError;
use cloacina::security::ownership::{
    AgentOwner, DeliveryScope, DispatchTarget, Refusal, ReportCheck, ReportOrigin,
};
use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AgentOutcome, AgentResultRequest, AgentUndecodableRequest,
    FailureClassification, WORK_PACKET_KIND,
};
use cloacina_service_dal::ServiceDal;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};
use tracing::{debug, info, warn};

/// The Postgres `NOTIFY` channel of the `fleet_result_inbox` insert trigger.
pub const RESULT_INBOX_CHANNEL: &str = "fleet_result_inbox";

/// How often a replica with waits reads the inbox without a `NOTIFY`. This
/// read is the backstop for a missed notification: the listener connects
/// again after a connection loss. Thus it sets the longest delay of a stored
/// report.
pub(crate) const RESULT_INBOX_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// How long the inbox keeps a stored report. The replica that waits takes a
/// report within one check interval. Thus no wait exists for a row this old.
pub(crate) const RESULT_INBOX_RETENTION: Duration = Duration::from_secs(15 * 60);

/// How often a replica deletes the stored reports past the retention.
const RESULT_INBOX_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// The most ids in one inbox read.
const RESULT_INBOX_READ_CHUNK: usize = 500;

/// What a replica did with an incoming report ([`FleetCoordinator::accept`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accepted {
    /// A wait on this replica got the report.
    Local,
    /// This replica has no wait that the report resolves, so it stores the
    /// report. The replica that waits for it takes it, or the report goes by age.
    Stored,
    /// A wait on this replica is for this dispatch, but the report is not valid
    /// for it (CLOACINA-T-1050). The report comes from another tenant, or from an
    /// agent that is not the recipient of the packet. The replica stores nothing,
    /// and no state changes.
    Refused(Refusal),
}

/// An agent report with a checked sender: the caller key holds the agent that
/// the report names
/// ([`cloacina::security::ownership::Principal::may_act_as_agent`]).
/// `agent_tenant` is the tenant of the roster row of that agent.
///
/// This is also the payload of a `fleet_result_inbox` row. Some payloads do
/// not parse as this type: a server from before CLOACINA-T-1050 stored them
/// without a check of the sender. No replica takes such a payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckedReport {
    /// The tenant of the agent in the roster. `None`: an agent of no tenant.
    pub agent_tenant: Option<String>,
    /// The report as the agent sent it.
    pub report: AgentResultRequest,
}

impl CheckedReport {
    /// Builds one from the roster row that the route checked the caller key
    /// against.
    pub fn new(agent: &AgentOwner, report: AgentResultRequest) -> Self {
        Self {
            agent_tenant: agent.tenant_id.clone(),
            report,
        }
    }

    fn origin(&self) -> ReportOrigin<'_> {
        ReportOrigin {
            tenant_id: self.agent_tenant.as_deref(),
            agent_id: &self.report.agent_id,
            dispatch_id: self.report.dispatch_id.as_deref(),
        }
    }
}

/// One wait of an executor for an agent report.
struct Pending {
    /// Tells this wait from a later wait for the same id.
    wait_id: u64,
    /// Where the packet went: tenant, agent, dispatch id.
    target: DispatchTarget,
    /// The `delivery_outbox` row of the packet, after the executor adds it. It
    /// records a re-target: `reassign_open_rows` writes a new recipient into it
    /// when the registry evicts the agent.
    packet_row: Option<i64>,
    tx: oneshot::Sender<AgentResultRequest>,
}

/// What a report is to the waits of this replica.
enum Judged {
    /// No wait here has this id.
    NoWait,
    /// The wait `wait_id` takes the report.
    Accept { wait_id: u64 },
    /// A wait here has this id and does not take the report.
    Refuse(Refusal),
}

/// The executors of this replica that wait for an agent report. See the
/// module documentation.
#[derive(Default)]
pub struct FleetCoordinator {
    pending: Mutex<HashMap<UniversalUuid, Pending>>,
    next_wait_id: AtomicU64,
}

impl FleetCoordinator {
    /// Makes a coordinator with no wait.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a wait for the report of one dispatch, and gives the receiver
    /// that the executor awaits. `id` is the task execution id, or the poll id of
    /// a poll. `target` tells where the packet goes. Only a report that
    /// [`DispatchTarget::check_report`] accepts resolves the wait
    /// (CLOACINA-A-0016, CLOACINA-T-1050).
    ///
    /// Register before you add the packet to the outbox, so that a fast agent
    /// cannot report before the wait exists. Then call
    /// [`packet_enqueued`](Self::packet_enqueued). If the executor drops the
    /// receiver, a later report for the id is an orphan.
    pub fn register_dispatch(
        &self,
        id: UniversalUuid,
        target: DispatchTarget,
    ) -> oneshot::Receiver<AgentResultRequest> {
        let (tx, rx) = oneshot::channel();
        let wait_id = self.next_wait_id.fetch_add(1, Ordering::Relaxed);
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let pending = Pending {
            wait_id,
            target,
            packet_row: None,
            tx,
        };
        if let Some(_prev) = g.insert(id, pending) {
            warn!(
                task_id = %id,
                "FleetCoordinator: replaced an existing pending entry — \
                 the prior executor invocation will see its oneshot drop"
            );
        }
        rx
    }

    /// Tells the wait for `id` which outbox row holds its packet. A report can
    /// come from an agent that is not the agent of the first packet. The wait
    /// takes it only when this row now has that agent as its recipient: a packet
    /// that the server re-targeted after an eviction. Without the row, the wait
    /// refuses such a report.
    pub fn packet_enqueued(&self, id: UniversalUuid, outbox_row_id: i64) {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = g.get_mut(&id) {
            p.packet_row = Some(outbox_row_id);
        }
    }

    /// The outbox row of the packet of the wait for `id`, after
    /// [`packet_enqueued`](Self::packet_enqueued) named it. `None` when this
    /// replica has no wait for `id`.
    pub(crate) fn packet_row(&self, id: UniversalUuid) -> Option<i64> {
        let g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&id).and_then(|p| p.packet_row)
    }

    /// Whether a live wait on this replica waits for the report of the dispatch
    /// `dispatch_id` of `id` (CLOACINA-T-1349). A live wait has that dispatch id,
    /// and its receiver still exists. A wait whose executor dropped the receiver
    /// is not live.
    pub(crate) fn is_waiting_for(&self, id: UniversalUuid, dispatch_id: &str) -> bool {
        let g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&id).is_some_and(|p| {
            p.target.dispatch_id.as_deref() == Some(dispatch_id) && !p.tx.is_closed()
        })
    }

    /// Whether a wait on this replica takes `report`. Reads the outbox row of the
    /// packet when the report comes from an agent that is not the agent of the
    /// first packet. `Err`: that read failed, so there is no answer yet.
    async fn judge(
        &self,
        db: &DAL,
        id: UniversalUuid,
        report: &CheckedReport,
    ) -> Result<Judged, ValidationError> {
        let (wait_id, check, packet_row) = {
            let g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            match g.get(&id) {
                None => return Ok(Judged::NoWait),
                Some(p) => (
                    p.wait_id,
                    p.target.check_report(&report.origin()),
                    p.packet_row,
                ),
            }
        };
        match check {
            ReportCheck::Accept => Ok(Judged::Accept { wait_id }),
            ReportCheck::Refuse(why) => Ok(Judged::Refuse(why)),
            ReportCheck::IfRetargeted => {
                let Some(row_id) = packet_row else {
                    return Ok(Judged::Refuse(Refusal::NotTheTarget));
                };
                let scope =
                    DeliveryScope::of_agent(&report.report.agent_id, report.agent_tenant.clone());
                match db.delivery_outbox().get(row_id).await? {
                    Some(row) if scope.owns_row(&row.recipient, row.tenant_id.as_deref()) => {
                        Ok(Judged::Accept { wait_id })
                    }
                    _ => Ok(Judged::Refuse(Refusal::NotTheTarget)),
                }
            }
        }
    }

    /// Gives `report` to the wait `wait_id` for `id`. `Err(report)`: that wait
    /// does not exist now (it ended, or a newer wait replaced it), or the executor
    /// dropped its receiver.
    // The error hands the report back to the caller; boxing it buys nothing.
    #[allow(clippy::result_large_err)]
    fn resolve(
        &self,
        id: UniversalUuid,
        wait_id: u64,
        report: AgentResultRequest,
    ) -> Result<(), AgentResultRequest> {
        let pending = {
            let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            match g.get(&id) {
                Some(p) if p.wait_id == wait_id => g.remove(&id),
                _ => None,
            }
        };
        match pending {
            Some(p) => p.tx.send(report).inspect_err(|_| {
                debug!(
                    task_id = %id,
                    "FleetCoordinator: pending receiver dropped before forward; \
                     likely executor canceled or timed out"
                );
            }),
            None => Err(report),
        }
    }

    /// Takes in a report that got to this replica (CLOACINA-T-1015).
    ///
    /// - A wait on this replica that the report resolves gets it:
    ///   [`Accepted::Local`].
    /// - Maybe no wait here has the id, or a wait here is for another dispatch of
    ///   the task. Then the function stores the report in `db` for the replica
    ///   that waits: [`Accepted::Stored`]. `db` is the admin database, which all
    ///   replicas share. A stored report that no replica takes goes by age and
    ///   changes no state.
    /// - A wait here is for this dispatch, but the report is not valid for it. It
    ///   comes from another tenant, or from an agent that is not the recipient of
    ///   the packet. The result is [`Accepted::Refused`]. The function logs it and
    ///   counts it in `cloacina_fleet_refused_results_total`.
    ///
    /// # Errors
    ///
    /// Returns a text when the function did not give the report to a wait and did
    /// not store it. The caller must tell the agent, so that the agent sends it
    /// again.
    pub async fn accept(
        &self,
        db: &DAL,
        id: UniversalUuid,
        report: CheckedReport,
    ) -> Result<Accepted, String> {
        let judged = self
            .judge(db, id, &report)
            .await
            .map_err(|e| format!("read the packet row of the dispatch: {e}"))?;
        let report = match judged {
            Judged::Accept { wait_id } => {
                let CheckedReport {
                    agent_tenant,
                    report,
                } = report;
                match self.resolve(id, wait_id, report) {
                    Ok(()) => return Ok(Accepted::Local),
                    Err(report) => CheckedReport {
                        agent_tenant,
                        report,
                    },
                }
            }
            Judged::NoWait => report,
            // Another dispatch of the task can wait on another replica.
            Judged::Refuse(Refusal::OtherDispatch | Refusal::NoDispatchId) => {
                debug!(
                    task_id = %id,
                    "FleetCoordinator: report is for a different dispatch of this task (orphan); \
                     the pending wait stays"
                );
                report
            }
            Judged::Refuse(why) => {
                refused(id, &report, why);
                return Ok(Accepted::Refused(why));
            }
        };
        let payload =
            serde_json::to_vec(&report).map_err(|e| format!("serialize agent report: {e}"))?;
        db.fleet_result_inbox()
            .store(id, report.report.dispatch_id.clone(), payload)
            .await
            .map_err(|e| format!("store agent report: {e}"))?;
        count_stored_for_replica(report.agent_tenant.as_deref());
        Ok(Accepted::Stored)
    }

    /// Takes the stored reports that the waits of this replica accept, and
    /// resolves those waits. Returns the number of resolved waits.
    ///
    /// A stored report passes the same check as a local report
    /// ([`DispatchTarget::check_report`]). The function takes a row only when a
    /// wait here accepts it. It gives the report to the wait only when the delete
    /// of this replica removed the row. Thus a report gets to one wait only. The
    /// function does not touch the other rows, and they go by age:
    /// - a row for another dispatch of a task that waits here;
    /// - a row from another tenant or from the wrong agent;
    /// - a row whose payload is not a [`CheckedReport`].
    // Cognitive complexity 38 (limit 25), 10 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(crate) async fn collect_stored(&self, inbox: &DAL) -> Result<usize, ValidationError> {
        let ids = self.waiting_ids();
        let mut resolved = 0usize;
        for chunk in ids.chunks(RESULT_INBOX_READ_CHUNK) {
            let rows = inbox.fleet_result_inbox().list_for(chunk).await?;
            for row in rows {
                let id = row.task_execution_id;
                let checked: CheckedReport = match serde_json::from_slice(&row.payload) {
                    Ok(r) => r,
                    Err(e) => {
                        debug!(
                            task_id = %id,
                            error = %e,
                            "fleet result inbox: stored report is not a checked report; left to \
                             go by age"
                        );
                        continue;
                    }
                };
                let wait_id = match self.judge(inbox, id, &checked).await? {
                    Judged::Accept { wait_id } => wait_id,
                    Judged::NoWait
                    | Judged::Refuse(Refusal::OtherDispatch | Refusal::NoDispatchId) => continue,
                    Judged::Refuse(why) => {
                        debug!(
                            task_id = %id,
                            agent_id = %checked.report.agent_id,
                            reason = %why,
                            "fleet result inbox: stored report may not resolve the wait here; \
                             left to go by age"
                        );
                        continue;
                    }
                };
                if !inbox.fleet_result_inbox().take(row.id).await? {
                    continue;
                }
                match self.resolve(id, wait_id, checked.report) {
                    Ok(()) => {
                        debug!(
                            task_id = %id,
                            "fleet result inbox: report from another replica resolved a wait here"
                        );
                        resolved += 1;
                    }
                    Err(orphan) => {
                        // The wait ended between the check and the forward.
                        metrics::counter!("cloacina_fleet_orphan_results_total").increment(1);
                        info!(
                            task_id = %id,
                            agent_id = %orphan.agent_id,
                            attempt = orphan.attempt,
                            dispatch_id = ?orphan.dispatch_id,
                            "stored agent result is for no pending dispatch (orphan): no state changed"
                        );
                    }
                }
            }
        }
        Ok(resolved)
    }

    /// The ids this replica waits for.
    fn waiting_ids(&self) -> Vec<UniversalUuid> {
        let g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        g.keys().copied().collect()
    }

    /// Removes a pending entry and sends nothing. The executor calls it when it
    /// stops before it awaits the oneshot, for example after an outbox failure.
    pub fn cancel(&self, task_execution_id: UniversalUuid) {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        g.remove(&task_execution_id);
    }

    /// The number of pending waits, for metrics and debugging.
    pub fn pending_count(&self) -> usize {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// Counts a report that this replica stored for the replica that dispatched
/// its task (CLOACINA-T-1165). The behaviour suite reads it. It shows that a
/// result got to a replica that did not dispatch the task. The label is the
/// tenant of the agent that sent the report. It is `none` for an agent row
/// with no tenant.
fn count_stored_for_replica(tenant: Option<&str>) {
    metrics::counter!(
        "cloacina_fleet_results_stored_for_replica_total",
        "tenant" => tenant.unwrap_or("none").to_string()
    )
    .increment(1);
}

/// Logs and counts a report that a wait for its own dispatch refused
/// (CLOACINA-T-1050). The sender is in another tenant than the dispatch, or
/// the sender is an agent that is not the recipient of the packet.
fn refused(id: UniversalUuid, report: &CheckedReport, why: Refusal) {
    metrics::counter!("cloacina_fleet_refused_results_total", "reason" => why.as_str())
        .increment(1);
    warn!(
        task_id = %id,
        agent_id = %report.report.agent_id,
        agent_tenant = ?report.agent_tenant,
        dispatch_id = ?report.report.dispatch_id,
        reason = %why,
        "agent result refused: the sender is not the agent this dispatch went to; no state changed"
    );
}

/// What became of an agent's "cannot decode" message
/// ([`fail_undecodable_packet`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Undecodable {
    /// The task or the poll of the packet got a failure report; this is
    /// what [`FleetCoordinator::accept`] did with it.
    Failed(Accepted),
    /// The row has an ack already: the work of the packet ended. Nothing
    /// changed.
    AlreadyAcked,
    /// No row has the id. Nothing changed.
    NoRow,
    /// The recipient or the tenant of the row is not the agent that sent the
    /// message. Nothing changed.
    NotOwned,
    /// The row is no work packet, or the server cannot read the ids of its
    /// own packet. Nothing changed.
    NotAPacket,
}

/// The ids a report needs, read from the payload of a packet row.
fn packet_ids(kind: &str, payload: &[u8]) -> Option<(UniversalUuid, i32, Option<String>)> {
    let packet: serde_json::Value = serde_json::from_slice(payload).ok()?;
    let text = |key: &str| packet.get(key).and_then(|v| v.as_str());
    if kind == WORK_PACKET_KIND {
        let id = uuid::Uuid::parse_str(text("task_execution_id")?).ok()?;
        let attempt = packet.get("attempt").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
        Some((
            UniversalUuid(id),
            attempt,
            text("dispatch_id").map(str::to_string),
        ))
    } else if kind == cloacina::fleet::POLL_PACKET_KIND {
        // CLOACINA-T-1077: a poll ends with the failure; nothing fires.
        let id = uuid::Uuid::parse_str(text("poll_id")?).ok()?;
        Some((UniversalUuid(id), 1, None))
    } else {
        None
    }
}

/// The longest decode error of an agent that goes into the task's error.
const UNDECODABLE_ERROR_MAX_CHARS: usize = 300;

/// Ends the wait for a packet that its agent cannot decode (CLOACINA-T-1058).
///
/// The agent has no task id, because it cannot read the packet. Thus it
/// names the delivery outbox row. `agent` is the roster row that the route
/// checked the caller key against. The row must have that agent as its
/// recipient, in the tenant of that agent ([`DeliveryScope::owns_row`]).
///
/// An ack has the same rule (CLOACINA-T-1052). A message for another row
/// changes nothing. The function logs it and counts it in
/// `cloacina_fleet_refused_undecodable_total`.
///
/// For its own row, the server reads the task id or the poll id from the
/// packet that it wrote. It gives [`FleetCoordinator::accept`] a failure
/// report in the name of the agent. Thus the rules of a report apply. Only
/// the dispatch of the packet resolves, on this replica or through the inbox.
///
/// The failure is a task error: the retry policy of the task decides the next
/// run. A poll ends with the error. The counter
/// `cloacina_fleet_undecodable_packets_total` counts each one.
///
/// # Errors
///
/// Returns a text when the function cannot read the row. It also returns one
/// when it did not give the report to a wait and did not store it. The agent
/// sends the message again.
pub async fn fail_undecodable_packet(
    coordinator: &FleetCoordinator,
    db: &DAL,
    agent: &AgentOwner,
    req: &AgentUndecodableRequest,
) -> Result<Undecodable, String> {
    let Some(row) = db
        .delivery_outbox()
        .get(req.push_id)
        .await
        .map_err(|e| format!("read the packet row: {e}"))?
    else {
        return Ok(Undecodable::NoRow);
    };
    let scope = DeliveryScope::of_agent(&req.agent_id, agent.tenant_id.clone());
    if !scope.owns_row(&row.recipient, row.tenant_id.as_deref()) {
        metrics::counter!("cloacina_fleet_refused_undecodable_total").increment(1);
        warn!(
            push_id = req.push_id,
            agent_id = %req.agent_id,
            agent_tenant = ?agent.tenant_id,
            "undecodable-packet message refused: the row is not addressed to this agent; \
             nothing changed"
        );
        return Ok(Undecodable::NotOwned);
    }
    if row.delivery_state == cloacina::models::delivery_outbox::DeliveryState::Acked.as_str() {
        return Ok(Undecodable::AlreadyAcked);
    }
    let Some((id, attempt, dispatch_id)) = packet_ids(&row.kind, &row.payload) else {
        warn!(
            push_id = req.push_id,
            agent_id = %req.agent_id,
            kind = %row.kind,
            "undecodable-packet message for a row that is no readable work packet; \
             nothing changed"
        );
        return Ok(Undecodable::NotAPacket);
    };
    metrics::counter!("cloacina_fleet_undecodable_packets_total", "kind" => row.kind.clone())
        .increment(1);
    let agent_error: String = req
        .error
        .chars()
        .take(UNDECODABLE_ERROR_MAX_CHARS)
        .collect();
    let message = format!(
        "agent {} (version {}) could not decode the packet in delivery row {}: {}. \
         The server (version {}) and the agent are probably different versions: \
         run the same version on both.",
        req.agent_id,
        req.agent_version.as_deref().unwrap_or("unknown"),
        req.push_id,
        agent_error,
        env!("CARGO_PKG_VERSION"),
    );
    warn!(
        push_id = req.push_id,
        task_id = %id,
        agent_id = %req.agent_id,
        kind = %row.kind,
        error = %agent_error,
        "agent could not decode a packet: failing its dispatch (version mismatch?)"
    );
    let report = AgentResultRequest {
        protocol_version: AGENT_PROTOCOL_VERSION,
        agent_id: req.agent_id.clone(),
        task_execution_id: id.0.to_string(),
        attempt,
        dispatch_id,
        duration_ms: 0,
        outcome: AgentOutcome::Failure {
            message,
            classification: FailureClassification::TaskError,
            retry_hint: None,
        },
        output: None,
    };
    coordinator
        .accept(db, id, CheckedReport::new(agent, report))
        .await
        .map(Undecodable::Failed)
}

/// Deletes the stored reports older than `retention`. Each one is a report
/// that no wait took (CLOACINA-A-0017). The counter
/// `cloacina_fleet_orphan_results_total` counts them. Returns the number of
/// deleted reports.
///
/// # Errors
///
/// Returns the error of the database when it cannot delete the reports.
pub async fn sweep_result_inbox(
    inbox: &DAL,
    retention: Duration,
) -> Result<usize, ValidationError> {
    let retention = chrono::Duration::from_std(retention).unwrap_or(chrono::Duration::days(365));
    let cutoff = UniversalTimestamp(chrono::Utc::now() - retention);
    let deleted = inbox.fleet_result_inbox().delete_older_than(cutoff).await?;
    if deleted > 0 {
        metrics::counter!("cloacina_fleet_orphan_results_total").increment(deleted as u64);
        info!(
            deleted,
            "fleet result inbox: deleted stored agent results that no dispatch waited for \
             (orphans): no state changed"
        );
    }
    Ok(deleted)
}

/// The loop of each replica over the fleet result inbox (CLOACINA-T-1015).
///
/// It calls `FleetCoordinator::collect_stored` when `wake` fires. `wake` is
/// the Postgres `NOTIFY` of an insert, which
/// `cloacina::delivery::run_pg_listener` sends on [`RESULT_INBOX_CHANNEL`].
/// It also calls it each `RESULT_INBOX_CHECK_INTERVAL`. It calls
/// [`sweep_result_inbox`] each minute. A read with no waits on this replica
/// does not use the database. The loop runs until `shutdown` becomes `true`
/// or its sender drops.
// Cognitive complexity 33 (limit 25), 12 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn run_result_inbox(
    coordinator: Arc<FleetCoordinator>,
    inbox: DAL,
    wake: WakeHandle,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut check = tokio::time::interval(RESULT_INBOX_CHECK_INTERVAL);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut sweep = tokio::time::interval(RESULT_INBOX_SWEEP_INTERVAL);
    sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = wake.notified() => {}
            _ = check.tick() => {}
            _ = sweep.tick() => {
                if let Err(e) = sweep_result_inbox(&inbox, RESULT_INBOX_RETENTION).await {
                    warn!(error = %e, "fleet result inbox: sweep failed");
                }
                continue;
            }
            res = shutdown.changed() => {
                if res.is_err() || *shutdown.borrow() {
                    break;
                }
                continue;
            }
        }
        if let Err(e) = coordinator.collect_stored(&inbox).await {
            warn!(error = %e, "fleet result inbox: read failed; the next tick tries again");
        }
    }
    debug!("fleet result inbox: loop stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_fleet_protocol::{AGENT_PROTOCOL_VERSION, AgentOutcome};

    const TENANT: &str = "tenant-a";
    const AGENT: &str = "agent-a";

    /// CLOACINA-T-1077: the server reads the poll id of its own poll packet,
    /// so an agent that cannot decode one ends the poll's wait at once.
    #[test]
    fn the_poll_id_of_a_poll_packet_is_read() {
        let id = uuid::Uuid::new_v4();
        let payload = serde_json::to_vec(&serde_json::json!({
            "poll_id": id.to_string(),
            "trigger_name": "watch_inbox",
        }))
        .unwrap();
        let (read, attempt, dispatch) =
            packet_ids(cloacina::fleet::POLL_PACKET_KIND, &payload).expect("ids");
        assert_eq!(read, UniversalUuid(id));
        assert_eq!(attempt, 1);
        assert!(dispatch.is_none());
    }

    /// A task dispatch `dispatch` to [`AGENT`] in [`TENANT`].
    fn task_target(dispatch: &str) -> DispatchTarget {
        DispatchTarget {
            tenant_id: Some(TENANT.to_string()),
            agent_id: AGENT.to_string(),
            dispatch_id: Some(dispatch.to_string()),
        }
    }

    /// A poll to [`AGENT`] in [`TENANT`]: no dispatch id.
    fn poll_target() -> DispatchTarget {
        DispatchTarget {
            tenant_id: Some(TENANT.to_string()),
            agent_id: AGENT.to_string(),
            dispatch_id: None,
        }
    }

    /// A report as the result route hands it in: sent by `agent`, whose
    /// roster row is in `tenant`.
    fn report_from(
        tenant: Option<&str>,
        agent: &str,
        task_id: UniversalUuid,
        dispatch: Option<&str>,
    ) -> CheckedReport {
        CheckedReport {
            agent_tenant: tenant.map(str::to_string),
            report: AgentResultRequest {
                protocol_version: AGENT_PROTOCOL_VERSION,
                agent_id: agent.to_string(),
                task_execution_id: task_id.0.to_string(),
                attempt: 1,
                dispatch_id: dispatch.map(str::to_string),
                duration_ms: 10,
                outcome: AgentOutcome::Success {
                    context: serde_json::json!({}),
                },
                output: None,
            },
        }
    }

    /// The report of the agent the packet went to.
    fn report_of(task_id: UniversalUuid, dispatch: &str) -> CheckedReport {
        report_from(Some(TENANT), AGENT, task_id, Some(dispatch))
    }

    // ── with no database ──────────────────────────────────────────────────
    //
    // These three need no row: a report that a local wait takes, or refuses
    // for its tenant or its agent, reads and writes nothing. They run with
    // no `sqlite` feature too. The handle is never connected.

    fn unconnected_db() -> DAL {
        DAL::new(cloacina::database::Database::new(
            "postgres://cloacina:cloacina@localhost:15432/cloacina",
            "cloacina",
            1,
        ))
    }

    #[tokio::test]
    async fn local_wait_takes_the_report_of_its_dispatch_agent_and_tenant() {
        let db = unconnected_db();
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let rx = coord.register_dispatch(task_id, task_target("d1"));
        let accepted = coord
            .accept(&db, task_id, report_of(task_id, "d1"))
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Local);
        assert!(rx.await.is_ok());
        assert_eq!(coord.pending_count(), 0);
    }

    #[tokio::test]
    async fn local_wait_refuses_a_report_from_another_tenant() {
        let db = unconnected_db();
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let mut rx = coord.register_dispatch(task_id, task_target("d1"));
        for dispatch in [Some("d1"), None] {
            let accepted = coord
                .accept(
                    &db,
                    task_id,
                    report_from(Some("tenant-b"), "agent-b", task_id, dispatch),
                )
                .await
                .unwrap();
            assert_eq!(accepted, Accepted::Refused(Refusal::OtherTenant));
        }
        assert_eq!(coord.pending_count(), 1);
        assert!(rx.try_recv().is_err(), "the wait is not resolved");
    }

    #[tokio::test]
    async fn local_wait_refuses_a_report_from_another_agent_of_the_tenant() {
        let db = unconnected_db();
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let mut rx = coord.register_dispatch(task_id, task_target("d1"));
        let accepted = coord
            .accept(
                &db,
                task_id,
                report_from(Some(TENANT), "agent-other", task_id, Some("d1")),
            )
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Refused(Refusal::NotTheTarget));
        assert_eq!(coord.pending_count(), 1);
        assert!(rx.try_recv().is_err(), "the wait is not resolved");
    }

    // Two replicas are two coordinators over one database. SQLite in memory
    // stands in for the shared Postgres: no NOTIFY, so the tests call
    // `collect_stored` as the tick of `run_result_inbox` does.
    #[cfg(feature = "sqlite")]
    async fn shared_db() -> DAL {
        let url = format!(
            "file:fleet_coordinator_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = cloacina::database::Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    #[cfg(feature = "sqlite")]
    async fn stored_rows(db: &DAL, task_id: UniversalUuid) -> usize {
        db.fleet_result_inbox()
            .list_for(&[task_id])
            .await
            .unwrap()
            .len()
    }

    /// Enqueue a work packet for `agent` in `tenant`, as the executor does.
    #[cfg(feature = "sqlite")]
    async fn enqueue_packet(db: &DAL, tenant: &str, agent: &str) -> i64 {
        db.delivery_outbox()
            .enqueue(cloacina::models::delivery_outbox::NewDeliveryOutbox {
                recipient: format!("{}{agent}", cloacina_fleet_protocol::AGENT_RECIPIENT_PREFIX),
                kind: "work_packet".to_string(),
                tenant_id: Some(tenant.to_string()),
                payload: b"{}".to_vec(),
            })
            .await
            .unwrap()
            .id
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_report_of_the_dispatch_resolves_the_wait() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let rx = coord.register_dispatch(task_id, task_target("d1"));
        let accepted = coord
            .accept(&db, task_id, report_of(task_id, "d1"))
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Local);
        assert_eq!(rx.await.unwrap().dispatch_id.as_deref(), Some("d1"));
        assert_eq!(stored_rows(&db, task_id).await, 0, "not stored");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_report_nobody_waits_for_is_stored() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let accepted = coord
            .accept(&db, task_id, report_of(task_id, "d1"))
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Stored);
        assert_eq!(stored_rows(&db, task_id).await, 1);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn cancel_removes_the_wait_so_a_later_report_is_an_orphan() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let _rx = coord.register_dispatch(task_id, task_target("d1"));
        coord.cancel(task_id);
        let accepted = coord
            .accept(&db, task_id, report_of(task_id, "d1"))
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Stored);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn report_of_another_dispatch_is_orphan_and_the_wait_stays() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let rx = coord.register_dispatch(task_id, task_target("second"));

        let stale = coord
            .accept(&db, task_id, report_of(task_id, "first"))
            .await
            .unwrap();
        assert_eq!(stale, Accepted::Stored);
        assert_eq!(coord.pending_count(), 1);

        let current = coord
            .accept(&db, task_id, report_of(task_id, "second"))
            .await
            .unwrap();
        assert_eq!(current, Accepted::Local);
        assert_eq!(rx.await.unwrap().dispatch_id.as_deref(), Some("second"));
    }

    /// CLOACINA-T-1050: no agent from before the dispatch id exists, so a
    /// report with no id does not resolve a task dispatch.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn report_with_no_dispatch_id_is_an_orphan_for_a_task_dispatch() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let mut rx = coord.register_dispatch(task_id, task_target("d1"));
        let accepted = coord
            .accept(
                &db,
                task_id,
                report_from(Some(TENANT), AGENT, task_id, None),
            )
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Stored);
        assert_eq!(coord.pending_count(), 1);
        assert!(rx.try_recv().is_err(), "the wait is not resolved");
        // Stored, never taken: it goes by age.
        assert_eq!(coord.collect_stored(&db).await.unwrap(), 0);
        assert_eq!(stored_rows(&db, task_id).await, 1);
    }

    /// CLOACINA-T-1050, across tenants. An agent of tenant B cannot resolve a wait
    /// of tenant A, also with the right task id and the right dispatch id. A key
    /// with no tenant cannot resolve it either.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_report_from_another_tenant_cannot_resolve_the_wait() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let mut rx = coord.register_dispatch(task_id, task_target("d1"));
        coord.packet_enqueued(task_id, enqueue_packet(&db, TENANT, AGENT).await);

        for (tenant, agent) in [
            (Some("tenant-b"), "agent-b"),
            // The same agent id, claimed to be in another tenant.
            (Some("tenant-b"), AGENT),
            (None, "agent-of-no-tenant"),
        ] {
            let accepted = coord
                .accept(
                    &db,
                    task_id,
                    report_from(tenant, agent, task_id, Some("d1")),
                )
                .await
                .unwrap();
            assert_eq!(accepted, Accepted::Refused(Refusal::OtherTenant));
        }
        // With no dispatch id it is refused the same way, and not stored.
        let accepted = coord
            .accept(
                &db,
                task_id,
                report_from(Some("tenant-b"), "agent-b", task_id, None),
            )
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Refused(Refusal::OtherTenant));

        assert_eq!(coord.pending_count(), 1);
        assert!(rx.try_recv().is_err(), "the wait is not resolved");
        assert_eq!(stored_rows(&db, task_id).await, 0);

        // The real report still resolves it.
        let accepted = coord
            .accept(&db, task_id, report_of(task_id, "d1"))
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Local);
        assert!(rx.await.is_ok());
    }

    /// CLOACINA-T-1050, inside one tenant: a registered agent of the same tenant
    /// that did not get the packet cannot resolve the wait.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_report_from_another_agent_of_the_tenant_cannot_resolve_the_wait() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let mut rx = coord.register_dispatch(task_id, task_target("d1"));

        // Before the executor has named the outbox row.
        let accepted = coord
            .accept(
                &db,
                task_id,
                report_from(Some(TENANT), "agent-other", task_id, Some("d1")),
            )
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Refused(Refusal::NotTheTarget));

        // With the row: it is addressed to AGENT, not to the sender.
        coord.packet_enqueued(task_id, enqueue_packet(&db, TENANT, AGENT).await);
        let accepted = coord
            .accept(
                &db,
                task_id,
                report_from(Some(TENANT), "agent-other", task_id, Some("d1")),
            )
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Refused(Refusal::NotTheTarget));

        assert_eq!(coord.pending_count(), 1);
        assert!(rx.try_recv().is_err(), "the wait is not resolved");
        assert_eq!(stored_rows(&db, task_id).await, 0);
    }

    /// CLOACINA-T-1050: when the registry evicts the agent, `reassign_open_rows`
    /// re-targets its packet. The report of the new agent resolves the wait. A
    /// third agent of the tenant still cannot resolve it.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_report_of_the_agent_a_packet_was_retargeted_to_resolves_the_wait() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let mut rx = coord.register_dispatch(task_id, task_target("d1"));
        coord.packet_enqueued(task_id, enqueue_packet(&db, TENANT, AGENT).await);

        let moved = db
            .delivery_outbox()
            .reassign_open_rows(
                &format!("agent:{AGENT}"),
                &format!("agent:{}", "agent-live"),
            )
            .await
            .unwrap();
        assert_eq!(moved, 1);

        let third = coord
            .accept(
                &db,
                task_id,
                report_from(Some(TENANT), "agent-third", task_id, Some("d1")),
            )
            .await
            .unwrap();
        assert_eq!(third, Accepted::Refused(Refusal::NotTheTarget));
        assert!(rx.try_recv().is_err());

        let accepted = coord
            .accept(
                &db,
                task_id,
                report_from(Some(TENANT), "agent-live", task_id, Some("d1")),
            )
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Local);
        assert_eq!(rx.await.unwrap().agent_id, "agent-live");
    }

    /// The same, when the report of the new agent reaches another replica.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_stored_report_of_a_retargeted_packet_resolves_the_wait() {
        let db = shared_db().await;
        let dispatching = FleetCoordinator::new();
        let other = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let rx = dispatching.register_dispatch(task_id, task_target("d1"));
        dispatching.packet_enqueued(task_id, enqueue_packet(&db, TENANT, AGENT).await);
        db.delivery_outbox()
            .reassign_open_rows(&format!("agent:{AGENT}"), "agent:agent-live")
            .await
            .unwrap();

        let accepted = other
            .accept(
                &db,
                task_id,
                report_from(Some(TENANT), "agent-live", task_id, Some("d1")),
            )
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Stored);
        assert_eq!(dispatching.collect_stored(&db).await.unwrap(), 1);
        assert_eq!(rx.await.unwrap().agent_id, "agent-live");
    }

    /// Polls keep their own key (the poll id) and have no dispatch
    /// id. The tenant and agent check is the same.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_poll_takes_only_the_report_of_its_agent_and_tenant() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let poll_id = UniversalUuid::new_v4();
        let mut rx = coord.register_dispatch(poll_id, poll_target());
        coord.packet_enqueued(poll_id, enqueue_packet(&db, TENANT, AGENT).await);

        let other_tenant = coord
            .accept(
                &db,
                poll_id,
                report_from(Some("tenant-b"), "agent-b", poll_id, None),
            )
            .await
            .unwrap();
        assert_eq!(other_tenant, Accepted::Refused(Refusal::OtherTenant));
        let other_agent = coord
            .accept(
                &db,
                poll_id,
                report_from(Some(TENANT), "agent-other", poll_id, None),
            )
            .await
            .unwrap();
        assert_eq!(other_agent, Accepted::Refused(Refusal::NotTheTarget));
        assert!(rx.try_recv().is_err());

        let accepted = coord
            .accept(
                &db,
                poll_id,
                report_from(Some(TENANT), AGENT, poll_id, None),
            )
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Local);
        assert!(rx.await.is_ok());
    }

    // ── CLOACINA-T-1015: a report that reaches another replica ───────────

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn report_to_another_replica_resolves_the_wait_of_the_dispatching_replica() {
        let inbox = shared_db().await;
        let dispatching = FleetCoordinator::new();
        let other = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let rx = dispatching.register_dispatch(task_id, task_target("d1"));

        // The agent's POST lands on the replica that did not dispatch.
        let accepted = other
            .accept(&inbox, task_id, report_of(task_id, "d1"))
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Stored);
        assert_eq!(dispatching.pending_count(), 1);

        // The replica with no wait takes nothing.
        assert_eq!(other.collect_stored(&inbox).await.unwrap(), 0);
        // The replica that waits takes the report, one time.
        assert_eq!(dispatching.collect_stored(&inbox).await.unwrap(), 1);
        let got = rx.await.expect("the wait is resolved");
        assert_eq!(got.dispatch_id.as_deref(), Some("d1"));
        assert_eq!(dispatching.pending_count(), 0);
        assert_eq!(
            stored_rows(&inbox, task_id).await,
            0,
            "a taken report leaves no row"
        );
        assert_eq!(dispatching.collect_stored(&inbox).await.unwrap(), 0);
    }

    /// The value of one series in a Prometheus text page; 0 when it is not there.
    #[cfg(feature = "sqlite")]
    fn series_value(page: &str, series: &str) -> f64 {
        page.lines()
            .find_map(|line| line.strip_prefix(series))
            .and_then(|rest| rest.trim().parse().ok())
            .unwrap_or(0.0)
    }

    /// CLOACINA-T-1165: a replica that stores a report for the replica that
    /// dispatched the task counts it, with the agent's tenant as label. A report
    /// that gets to the replica that waits is not in the store or the count. Two
    /// replicas are two coordinators on one database. The recorder is local to
    /// the thread of the test.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_report_stored_for_the_dispatching_replica_is_counted() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let series =
            format!("cloacina_fleet_results_stored_for_replica_total{{tenant=\"{TENANT}\"}}");
        let count = || series_value(&handle.render(), &series);

        let inbox = shared_db().await;
        let dispatching = FleetCoordinator::new();
        let other = FleetCoordinator::new();
        assert_eq!(count(), 0.0);

        // The agent's POST lands on the replica that did not dispatch.
        let task_id = UniversalUuid::new_v4();
        let rx = dispatching.register_dispatch(task_id, task_target("d1"));
        let accepted = other
            .accept(&inbox, task_id, report_of(task_id, "d1"))
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Stored);
        assert_eq!(count(), 1.0, "the replica that stored it counts it");
        assert_eq!(dispatching.collect_stored(&inbox).await.unwrap(), 1);
        assert!(rx.await.is_ok());
        assert_eq!(count(), 1.0, "taking the report counts nothing more");

        // The agent's POST lands on the replica that waits.
        let local_id = UniversalUuid::new_v4();
        let rx = dispatching.register_dispatch(local_id, task_target("d1"));
        let accepted = dispatching
            .accept(&inbox, local_id, report_of(local_id, "d1"))
            .await
            .unwrap();
        assert_eq!(accepted, Accepted::Local);
        assert!(rx.await.is_ok());
        assert_eq!(
            count(),
            1.0,
            "a report taken where it landed is not counted"
        );
        assert!(
            !handle.render().contains("task_id"),
            "the counter has no task label"
        );
    }

    /// CLOACINA-T-1050: a stored report holds the tenant and the agent of its
    /// sender, and the replica that waits checks them. Some reports get to
    /// another replica and come from another tenant, or another agent of the
    /// tenant. The replica that waits does not take them.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_stored_report_is_checked_by_the_replica_that_takes_it() {
        let inbox = shared_db().await;
        let dispatching = FleetCoordinator::new();
        let other = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let mut rx = dispatching.register_dispatch(task_id, task_target("d1"));
        dispatching.packet_enqueued(task_id, enqueue_packet(&inbox, TENANT, AGENT).await);

        for forged in [
            report_from(Some("tenant-b"), "agent-b", task_id, Some("d1")),
            report_from(Some("tenant-b"), AGENT, task_id, Some("d1")),
            report_from(Some(TENANT), "agent-other", task_id, Some("d1")),
            report_from(Some(TENANT), AGENT, task_id, None),
        ] {
            let accepted = other.accept(&inbox, task_id, forged).await.unwrap();
            assert_eq!(accepted, Accepted::Stored, "the other replica has no wait");
        }
        assert_eq!(dispatching.collect_stored(&inbox).await.unwrap(), 0);
        assert_eq!(dispatching.pending_count(), 1);
        assert!(rx.try_recv().is_err(), "the wait is not resolved");
        assert_eq!(
            stored_rows(&inbox, task_id).await,
            4,
            "refused rows are not taken"
        );

        other
            .accept(&inbox, task_id, report_of(task_id, "d1"))
            .await
            .unwrap();
        assert_eq!(dispatching.collect_stored(&inbox).await.unwrap(), 1);
        assert_eq!(rx.await.unwrap().agent_id, AGENT);
    }

    /// A row that a server from before CLOACINA-T-1050 stored holds the bare
    /// report, with no check of its sender. It is never taken.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_stored_report_in_the_old_shape_is_not_taken() {
        let inbox = shared_db().await;
        let dispatching = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let mut rx = dispatching.register_dispatch(task_id, task_target("d1"));
        let bare = serde_json::to_vec(&report_of(task_id, "d1").report).unwrap();
        inbox
            .fleet_result_inbox()
            .store(task_id, Some("d1".to_string()), bare)
            .await
            .unwrap();
        assert_eq!(dispatching.collect_stored(&inbox).await.unwrap(), 0);
        assert!(rx.try_recv().is_err());
        assert_eq!(stored_rows(&inbox, task_id).await, 1);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn stored_report_of_an_older_dispatch_leaves_the_wait_and_goes_by_age() {
        let inbox = shared_db().await;
        let dispatching = FleetCoordinator::new();
        let other = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        // The task was dispatched again: the wait is for the second dispatch.
        let mut rx = dispatching.register_dispatch(task_id, task_target("second"));

        other
            .accept(&inbox, task_id, report_of(task_id, "first"))
            .await
            .unwrap();
        assert_eq!(dispatching.collect_stored(&inbox).await.unwrap(), 0);
        assert_eq!(dispatching.pending_count(), 1);
        assert!(rx.try_recv().is_err(), "the wait is not resolved");
        assert_eq!(
            stored_rows(&inbox, task_id).await,
            1,
            "the row of the older dispatch is not taken"
        );

        // The report of the second dispatch arrives and is taken.
        other
            .accept(&inbox, task_id, report_of(task_id, "second"))
            .await
            .unwrap();
        assert_eq!(dispatching.collect_stored(&inbox).await.unwrap(), 1);
        assert_eq!(rx.await.unwrap().dispatch_id.as_deref(), Some("second"));

        // The orphan is still there until the age sweep.
        assert_eq!(
            sweep_result_inbox(&inbox, Duration::from_secs(3600))
                .await
                .unwrap(),
            0
        );
        assert_eq!(sweep_result_inbox(&inbox, Duration::ZERO).await.unwrap(), 1);
        assert_eq!(stored_rows(&inbox, task_id).await, 0);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    #[ignore = "flaky: \"database table is locked\" on the shared SQLite test database; CLOACINA-T-1369"]
    async fn two_replicas_that_wait_for_one_id_get_one_report_between_them() {
        // Not a state the server makes (one executor holds the claim), but the
        // delete must still hand a row to one caller.
        let inbox = shared_db().await;
        let a = FleetCoordinator::new();
        let b = FleetCoordinator::new();
        let reporter = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let _rx_a = a.register_dispatch(task_id, task_target("d"));
        let _rx_b = b.register_dispatch(task_id, task_target("d"));
        reporter
            .accept(&inbox, task_id, report_of(task_id, "d"))
            .await
            .unwrap();
        let (ra, rb) = tokio::join!(a.collect_stored(&inbox), b.collect_stored(&inbox));
        assert_eq!(ra.unwrap() + rb.unwrap(), 1);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_inbox_loop_resolves_a_wait_on_a_wake() {
        let inbox = shared_db().await;
        let dispatching = Arc::new(FleetCoordinator::new());
        let other = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let rx = dispatching.register_dispatch(task_id, task_target("d1"));

        let wake = WakeHandle::new();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let loop_task = tokio::spawn(run_result_inbox(
            dispatching.clone(),
            inbox.clone(),
            wake.clone(),
            shutdown_rx,
        ));

        other
            .accept(&inbox, task_id, report_of(task_id, "d1"))
            .await
            .unwrap();
        wake.wake();
        let got = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .expect("the loop resolves the wait")
            .unwrap();
        assert_eq!(got.dispatch_id.as_deref(), Some("d1"));

        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(5), loop_task)
            .await
            .expect("the loop stops on shutdown")
            .unwrap();
    }

    // ── CLOACINA-T-1058: a packet its agent cannot decode ─────────────────

    #[cfg(feature = "sqlite")]
    fn owner(tenant: &str) -> AgentOwner {
        AgentOwner {
            tenant_id: Some(tenant.to_string()),
            owner_key_id: Some(uuid::Uuid::new_v4()),
        }
    }

    #[cfg(feature = "sqlite")]
    fn cannot_decode(agent: &str, push_id: i64) -> AgentUndecodableRequest {
        AgentUndecodableRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id: agent.to_string(),
            push_id,
            error: "deserialize WorkPacket JSON: missing field `artifact`".to_string(),
            agent_version: Some("0.0.1".to_string()),
        }
    }

    /// Enqueue a packet row of `kind` for [`AGENT`] in [`TENANT`].
    #[cfg(feature = "sqlite")]
    async fn enqueue_row(db: &DAL, kind: &str, payload: serde_json::Value) -> i64 {
        db.delivery_outbox()
            .enqueue(cloacina::models::delivery_outbox::NewDeliveryOutbox {
                recipient: format!("{}{AGENT}", cloacina_fleet_protocol::AGENT_RECIPIENT_PREFIX),
                kind: kind.to_string(),
                tenant_id: Some(TENANT.to_string()),
                payload: serde_json::to_vec(&payload).unwrap(),
            })
            .await
            .unwrap()
            .id
    }

    /// The row of a task packet, as the executor writes it (the fields the
    /// lookup reads).
    #[cfg(feature = "sqlite")]
    async fn enqueue_task_packet(db: &DAL, task_id: UniversalUuid, dispatch: &str) -> i64 {
        enqueue_row(
            db,
            WORK_PACKET_KIND,
            serde_json::json!({
                "protocol_version": AGENT_PROTOCOL_VERSION,
                "task_execution_id": task_id.0.to_string(),
                "attempt": 3,
                "dispatch_id": dispatch,
            }),
        )
        .await
    }

    #[cfg(feature = "sqlite")]
    async fn row_state(db: &DAL, id: i64) -> String {
        db.delivery_outbox()
            .get(id)
            .await
            .unwrap()
            .unwrap()
            .delivery_state
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn an_undecodable_task_packet_fails_its_dispatch_with_a_version_error() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let rx = coord.register_dispatch(task_id, task_target("d1"));
        let row = enqueue_task_packet(&db, task_id, "d1").await;
        coord.packet_enqueued(task_id, row);

        let got =
            fail_undecodable_packet(&coord, &db, &owner(TENANT), &cannot_decode(AGENT, row)).await;
        assert_eq!(got, Ok(Undecodable::Failed(Accepted::Local)));

        // The executor gets a report for the task found in the row.
        let report = rx.await.expect("the wait is resolved at once");
        assert_eq!(report.task_execution_id, task_id.0.to_string());
        assert_eq!(report.attempt, 3);
        assert_eq!(report.dispatch_id.as_deref(), Some("d1"));
        assert_eq!(report.agent_id, AGENT);
        match report.outcome {
            AgentOutcome::Failure {
                message,
                classification,
                ..
            } => {
                // A task error: the retry policy of the task decides.
                assert_eq!(classification, FailureClassification::TaskError);
                assert!(message.contains("could not decode"), "{message}");
                assert!(message.contains("different versions"), "{message}");
                assert!(message.contains("missing field `artifact`"), "{message}");
                assert!(message.contains("version 0.0.1"), "{message}");
                assert!(
                    message.contains(&format!("delivery row {row}")),
                    "{message}"
                );
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        assert_eq!(coord.pending_count(), 0);
        // The ack is the agent's: the message does not ack the row.
        assert_eq!(row_state(&db, row).await, "pending");
    }

    /// The message gets to a replica that does not wait for the task. That
    /// replica stores the failure, and the replica that dispatched the task takes
    /// it.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn an_undecodable_packet_fails_a_dispatch_of_another_replica() {
        let db = shared_db().await;
        let dispatcher = FleetCoordinator::new();
        let other = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let rx = dispatcher.register_dispatch(task_id, task_target("d1"));
        let row = enqueue_task_packet(&db, task_id, "d1").await;
        dispatcher.packet_enqueued(task_id, row);

        let got =
            fail_undecodable_packet(&other, &db, &owner(TENANT), &cannot_decode(AGENT, row)).await;
        assert_eq!(got, Ok(Undecodable::Failed(Accepted::Stored)));
        assert_eq!(dispatcher.collect_stored(&db).await.unwrap(), 1);
        assert!(matches!(
            rx.await.unwrap().outcome,
            AgentOutcome::Failure { .. }
        ));
    }

    /// The owner check of an ack (CLOACINA-T-1052) applies to this message.
    /// These senders cannot fail the dispatch of a row that is not theirs:
    /// - an agent of another tenant;
    /// - another agent of the tenant;
    /// - the same agent name in another tenant.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn an_undecodable_message_for_a_row_of_another_agent_changes_nothing() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let task_id = UniversalUuid::new_v4();
        let mut rx = coord.register_dispatch(task_id, task_target("d1"));
        let row = enqueue_task_packet(&db, task_id, "d1").await;
        coord.packet_enqueued(task_id, row);

        let no_tenant = AgentOwner {
            tenant_id: None,
            owner_key_id: Some(uuid::Uuid::new_v4()),
        };
        for (agent, agent_row) in [
            ("agent-b", owner("tenant-b")),
            ("agent-other", owner(TENANT)),
            (AGENT, owner("tenant-b")),
            (AGENT, no_tenant),
        ] {
            let got =
                fail_undecodable_packet(&coord, &db, &agent_row, &cannot_decode(agent, row)).await;
            assert_eq!(got, Ok(Undecodable::NotOwned), "{agent} {agent_row:?}");
        }
        assert_eq!(coord.pending_count(), 1);
        assert!(rx.try_recv().is_err(), "the wait is not resolved");
        assert_eq!(stored_rows(&db, task_id).await, 0, "nothing stored");
        assert_eq!(row_state(&db, row).await, "pending");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn an_undecodable_message_for_no_packet_changes_nothing() {
        let db = shared_db().await;
        let coord = FleetCoordinator::new();
        let agent_row = owner(TENANT);

        // No row has the id.
        let got =
            fail_undecodable_packet(&coord, &db, &agent_row, &cannot_decode(AGENT, 9_999)).await;
        assert_eq!(got, Ok(Undecodable::NoRow));

        // The agent's own row, of a kind that is no work packet.
        let other_kind = enqueue_row(&db, "work_packet", serde_json::json!({})).await;
        let got =
            fail_undecodable_packet(&coord, &db, &agent_row, &cannot_decode(AGENT, other_kind))
                .await;
        assert_eq!(got, Ok(Undecodable::NotAPacket));

        // The agent's own packet, acked already: its work ended.
        let task_id = UniversalUuid::new_v4();
        let mut rx = coord.register_dispatch(task_id, task_target("d1"));
        let acked = enqueue_task_packet(&db, task_id, "d1").await;
        assert!(
            db.delivery_outbox()
                .mark_acked_for(acked, &format!("agent:{AGENT}"), Some(TENANT))
                .await
                .unwrap()
        );
        let got =
            fail_undecodable_packet(&coord, &db, &agent_row, &cannot_decode(AGENT, acked)).await;
        assert_eq!(got, Ok(Undecodable::AlreadyAcked));
        assert!(rx.try_recv().is_err(), "the wait is not resolved");
    }

    #[test]
    fn pending_count_tracks_inserts_and_removals() {
        let coord = FleetCoordinator::new();
        assert_eq!(coord.pending_count(), 0);
        let a = UniversalUuid::new_v4();
        let b = UniversalUuid::new_v4();
        let _ra = coord.register_dispatch(a, task_target("d"));
        let _rb = coord.register_dispatch(b, poll_target());
        assert_eq!(coord.pending_count(), 2);
        coord.cancel(a);
        assert_eq!(coord.pending_count(), 1);
    }
}
