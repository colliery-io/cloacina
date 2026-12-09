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

//! Unified database models using custom SQL types
//!
//! These models use the unified schema with DbUuid, DbTimestamp, DbBool custom
//! SQL types that work with both PostgreSQL and SQLite backends.

use crate::database::schema::unified::audit_events;
use crate::database::schema::unified::{
    accumulator_boundaries, accumulator_checkpoints, agent_pools, contexts, delivery_outbox,
    execution_events, fleet_agents, fleet_result_inbox, key_trust_acls, login_throttle,
    package_artifacts, package_providers, package_signatures, reactor_owner_addresses,
    reactor_state, recovery_events, schedule_executions, schedules, secrets, signing_keys,
    state_accumulator_buffers, task_attempt_errors, task_attempt_outputs, task_execution_metadata,
    task_executions, tenant_data_keys, trusted_keys, workflow_execution_package_pins,
    workflow_executions, workflow_packages, workflow_registry, ws_tickets,
};
use crate::database::universal_types::{
    UniversalBinary, UniversalBool, UniversalTimestamp, UniversalUuid,
};
use diesel::prelude::*;

// =====================================================================// Context Models
// =====================================================================
/// Unified context model that works with both PostgreSQL and SQLite.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = contexts)]
pub struct UnifiedDbContext {
    pub id: UniversalUuid,
    pub value: String,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

/// Insertable context with explicit ID and timestamps (for SQLite compatibility).
#[derive(Debug, Insertable)]
#[diesel(table_name = contexts)]
pub struct NewUnifiedDbContext {
    pub id: UniversalUuid,
    pub value: String,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

// =====================================================================// Workflow Execution Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = workflow_executions)]
pub struct UnifiedWorkflowExecution {
    pub id: UniversalUuid,
    pub workflow_name: String,
    pub workflow_version: String,
    pub status: String,
    pub context_id: Option<UniversalUuid>,
    pub started_at: UniversalTimestamp,
    pub completed_at: Option<UniversalTimestamp>,
    pub error_details: Option<String>,
    pub recovery_attempts: i32,
    pub last_recovery_at: Option<UniversalTimestamp>,
    pub paused_at: Option<UniversalTimestamp>,
    pub pause_reason: Option<String>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    /// How this run was triggered (CLOACI-T-0776); `Some("manual")` for an
    /// operator REST run, `None` otherwise.
    pub trigger_origin: Option<String>,
    /// CLOACINA-T-1045: the workflow priority that was asked for. `None` on
    /// a row from before the column.
    pub priority_asked: Option<i32>,
    /// CLOACINA-T-1045: the workflow priority the execution runs at.
    pub priority: i32,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = workflow_executions)]
pub struct NewUnifiedWorkflowExecution {
    pub id: UniversalUuid,
    pub workflow_name: String,
    pub workflow_version: String,
    pub status: String,
    pub context_id: Option<UniversalUuid>,
    pub started_at: UniversalTimestamp,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    /// CLOACINA-T-1045: asked and given. `None` writes the column default.
    pub priority_asked: Option<i32>,
    pub priority: Option<i32>,
}

// =====================================================================// Task Execution Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = task_executions)]
pub struct UnifiedTaskExecution {
    pub id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    pub task_name: String,
    pub status: String,
    pub started_at: Option<UniversalTimestamp>,
    pub completed_at: Option<UniversalTimestamp>,
    pub attempt: i32,
    pub max_attempts: i32,
    pub error_details: Option<String>,
    pub trigger_rules: String,
    pub task_configuration: String,
    pub retry_at: Option<UniversalTimestamp>,
    pub last_error: Option<String>,
    pub recovery_attempts: i32,
    pub last_recovery_at: Option<UniversalTimestamp>,
    pub sub_status: Option<String>,
    pub claimed_by: Option<UniversalUuid>,
    pub heartbeat_at: Option<UniversalTimestamp>,
    pub waiting_since: Option<UniversalTimestamp>,
    pub artifact_fetch_wait_since: Option<UniversalTimestamp>,
    pub pool: Option<String>,
    pub cpu_request_millis: Option<i64>,
    pub memory_request_bytes: Option<i64>,
    pub fleet_agent_id: Option<String>,
    pub fleet_dispatch_id: Option<String>,
    pub fleet_packet_row_id: Option<i64>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    /// CLOACINA-T-1045: the priority of the task's workflow and the task's
    /// own priority, as given. The order of waiting work is by these two,
    /// then by `waiting_since`.
    pub workflow_priority: i32,
    pub task_priority: i32,
    /// CLOACINA-T-1136: the runner whose claim the fleet dispatch was
    /// recorded under.
    pub fleet_dispatch_claimed_by: Option<UniversalUuid>,
    /// CLOACINA-T-1123: the priority the task declares, as asked. `None`:
    /// it declares none and takes its workflow's.
    pub task_priority_asked: Option<i32>,
    /// CLOACINA-T-1148: why the task waits, as a short code; `None` when it
    /// does not wait or nothing put it off.
    pub wait_reason: Option<String>,
    /// CLOACINA-T-1148: the wait reason in words.
    pub wait_message: Option<String>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = task_executions)]
pub struct NewUnifiedTaskExecution {
    pub id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    pub task_name: String,
    pub status: String,
    pub attempt: i32,
    pub max_attempts: i32,
    pub trigger_rules: String,
    pub task_configuration: String,
    /// CLOACINA-T-1027: the task's agent pool (`None` = `default`) and its
    /// requests (`None` = none), from `Task::placement()`.
    pub pool: Option<String>,
    pub cpu_request_millis: Option<i64>,
    pub memory_request_bytes: Option<i64>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    /// CLOACINA-T-1045: `None` writes the column default, 5.
    pub workflow_priority: Option<i32>,
    pub task_priority: Option<i32>,
    /// CLOACINA-T-1123: the priority the task declares; `None` when it
    /// declares none.
    pub task_priority_asked: Option<i32>,
}

// =====================================================================// Task Execution Metadata Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = task_execution_metadata)]
pub struct UnifiedTaskExecutionMetadata {
    pub id: UniversalUuid,
    pub task_execution_id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    pub task_name: String,
    pub context_id: Option<UniversalUuid>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    pub context_size_bytes: Option<i64>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = task_execution_metadata)]
pub struct NewUnifiedTaskExecutionMetadata {
    pub id: UniversalUuid,
    pub task_execution_id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    pub task_name: String,
    pub context_id: Option<UniversalUuid>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    pub context_size_bytes: Option<i64>,
}

// =====================================================================// Recovery Event Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = recovery_events)]
pub struct UnifiedRecoveryEvent {
    pub id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    pub task_execution_id: Option<UniversalUuid>,
    pub recovery_type: String,
    pub recovered_at: UniversalTimestamp,
    pub details: Option<String>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = recovery_events)]
pub struct NewUnifiedRecoveryEvent {
    pub id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    pub task_execution_id: Option<UniversalUuid>,
    pub recovery_type: String,
    pub recovered_at: UniversalTimestamp,
    pub details: Option<String>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

// =====================================================================// Task Attempt Error Models
// =====================================================================
/// The error of one failed attempt of a task (CLOACINA-T-1100).
#[derive(Debug, Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = task_attempt_errors)]
pub struct TaskAttemptError {
    pub id: UniversalUuid,
    pub task_execution_id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    /// The attempt that failed, from 1.
    pub attempt: i32,
    /// The message: what `last_error` holds for the last attempt.
    pub message: String,
    /// The details (a Python traceback), cut to
    /// [`MAX_ERROR_DETAILS_BYTES`](crate::task_logs::MAX_ERROR_DETAILS_BYTES).
    pub details: Option<String>,
    pub failed_at: UniversalTimestamp,
}

impl TaskAttemptError {
    /// The row for `attempt` of a task, from the failure text: the message,
    /// and the details after the marker, cut as `error_details` is.
    pub fn new(
        task_execution_id: UniversalUuid,
        workflow_execution_id: UniversalUuid,
        attempt: i32,
        error_text: &str,
        failed_at: UniversalTimestamp,
    ) -> Self {
        let (message, details) = crate::task_logs::split_error_details(error_text);
        Self {
            id: UniversalUuid::new_v4(),
            task_execution_id,
            workflow_execution_id,
            attempt,
            message: message.to_string(),
            details: details.map(crate::task_logs::bound_error_details),
            failed_at,
        }
    }
}

// =====================================================================// Task Attempt Output Models
// =====================================================================
/// The end of the output of one attempt of a task (CLOACINA-T-1091). It is
/// task data: no `Debug` that prints it.
#[derive(Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = task_attempt_outputs)]
pub struct TaskAttemptOutput {
    pub id: UniversalUuid,
    pub task_execution_id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    /// The attempt, from 1.
    pub attempt: i32,
    /// The last bytes of the attempt's stdout and stderr, as one stream.
    pub output: String,
    /// How many bytes the attempt wrote in all.
    pub total_bytes: i64,
    /// `true` when `output` is not the whole stream.
    pub cut: UniversalBool,
    pub recorded_at: UniversalTimestamp,
}

impl std::fmt::Debug for TaskAttemptOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskAttemptOutput")
            .field("task_execution_id", &self.task_execution_id)
            .field("attempt", &self.attempt)
            .field("output_bytes", &self.output.len())
            .field("total_bytes", &self.total_bytes)
            .field("cut", &self.cut)
            .finish()
    }
}

// =====================================================================// Execution Event Models
// =====================================================================
/// Unified execution event model for audit trail of state transitions.
/// Append-only: events are never updated after creation.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = execution_events)]
pub struct UnifiedExecutionEvent {
    pub id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    pub task_execution_id: Option<UniversalUuid>,
    pub event_type: String,
    pub event_data: Option<String>,
    pub worker_id: Option<String>,
    pub created_at: UniversalTimestamp,
    pub sequence_num: i64,
    // CLOACI-T-0583 correlation columns. Nullable on the DB side; populated
    // when the calling context has them (server request handlers, per-tenant
    // runners) and left None on transitional paths.
    pub request_id: Option<UniversalUuid>,
    pub runner_id: Option<UniversalUuid>,
    pub tenant_id: Option<String>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = execution_events)]
pub struct NewUnifiedExecutionEvent {
    pub id: UniversalUuid,
    pub workflow_execution_id: UniversalUuid,
    pub task_execution_id: Option<UniversalUuid>,
    pub event_type: String,
    pub event_data: Option<String>,
    pub worker_id: Option<String>,
    pub created_at: UniversalTimestamp,
    /// CLOACI-T-0583: id of the originating request (from the tracing span,
    /// after T-0578 lands). `None` on transitional paths.
    pub request_id: Option<UniversalUuid>,
    /// CLOACI-T-0583: id of the runner instance that emitted the event.
    /// Populated for per-tenant runner emissions (after T-0580), `None` for
    /// the single-runner daemon path.
    pub runner_id: Option<UniversalUuid>,
    /// CLOACI-T-0583: tenant scope. Populated from `AuthenticatedKey`
    /// (server) or the current tenant context. `None` on the daemon path
    /// and on background-scheduler emissions that don't have a tenant.
    pub tenant_id: Option<String>,
}

// =====================================================================// Unified Delivery Outbox Models (substrate — S-0012 / A-0006)
// =====================================================================
/// Unified delivery-outbox row: durable, ack-tracked, recipient-addressed
/// push delivery for the interservice communication substrate.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = delivery_outbox)]
pub struct UnifiedDeliveryOutbox {
    pub id: i64,
    pub recipient: String,
    pub kind: String,
    pub tenant_id: Option<String>,
    pub payload: UniversalBinary,
    pub delivery_state: String,
    pub delivery_attempts: i32,
    pub created_at: UniversalTimestamp,
    pub delivered_at: Option<UniversalTimestamp>,
    pub acked_at: Option<UniversalTimestamp>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = delivery_outbox)]
pub struct NewUnifiedDeliveryOutbox {
    pub recipient: String,
    pub kind: String,
    pub tenant_id: Option<String>,
    pub payload: UniversalBinary,
    pub delivery_state: String,
    pub delivery_attempts: i32,
    pub created_at: UniversalTimestamp,
}

// =====================================================================// Fleet Result Inbox Models (CLOACINA-T-1015)
// =====================================================================
/// An agent report kept for the server replica that waits for it.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = fleet_result_inbox)]
pub struct UnifiedFleetResultInbox {
    pub id: UniversalUuid,
    pub task_execution_id: UniversalUuid,
    pub dispatch_id: Option<String>,
    pub payload: UniversalBinary,
    pub created_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = fleet_result_inbox)]
pub struct NewUnifiedFleetResultInbox {
    pub id: UniversalUuid,
    pub task_execution_id: UniversalUuid,
    pub dispatch_id: Option<String>,
    pub payload: UniversalBinary,
    pub created_at: UniversalTimestamp,
}

// =====================================================================// Unified WS Ticket Models (CLOACI-T-0916)
// =====================================================================
/// Single-use WebSocket auth ticket row. DB-backed so a ticket minted on one
/// server replica redeems on any other (no session affinity required).
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = ws_tickets)]
pub struct UnifiedWsTicket {
    pub ticket: String,
    pub key_id: UniversalUuid,
    pub key_name: String,
    pub permissions: String,
    pub tenant_id: Option<String>,
    pub is_admin: UniversalBool,
    pub created_at: UniversalTimestamp,
    pub expires_at: UniversalTimestamp,
    pub redeemed_at: Option<UniversalTimestamp>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = ws_tickets)]
pub struct NewUnifiedWsTicket {
    pub ticket: String,
    pub key_id: UniversalUuid,
    pub key_name: String,
    pub permissions: String,
    pub tenant_id: Option<String>,
    pub is_admin: UniversalBool,
    pub created_at: UniversalTimestamp,
    pub expires_at: UniversalTimestamp,
    pub redeemed_at: Option<UniversalTimestamp>,
}

// =====================================================================// Unified Login-Throttle Models (CLOACI-T-0923)
// =====================================================================
/// One failed-login counter. `throttle_key` is opaque and carries its own scope
/// prefix (`u:<tenant-or-_>/<username>` or `ip:<source>`) so the two scopes
/// share a table without colliding.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = login_throttle)]
pub struct UnifiedLoginThrottle {
    pub throttle_key: String,
    pub scope: String,
    pub failure_count: i32,
    pub first_failure_at: UniversalTimestamp,
    pub last_failure_at: UniversalTimestamp,
    pub locked_until: Option<UniversalTimestamp>,
}

#[derive(Debug, Clone, Insertable, AsChangeset)]
#[diesel(table_name = login_throttle)]
#[diesel(treat_none_as_null = true)]
pub struct NewUnifiedLoginThrottle {
    pub throttle_key: String,
    pub scope: String,
    pub failure_count: i32,
    pub first_failure_at: UniversalTimestamp,
    pub last_failure_at: UniversalTimestamp,
    pub locked_until: Option<UniversalTimestamp>,
}

// =====================================================================// Unified Fleet Agent Models (CLOACI-T-0916)
// =====================================================================
/// Execution-agent fleet roster row: register/heartbeat state persisted so
/// selection, capacity views and dead-agent reclaim are multi-replica correct.
/// `capabilities` is a JSON string array.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = fleet_agents)]
pub struct UnifiedFleetAgent {
    pub agent_id: String,
    pub tenant_id: Option<String>,
    pub target_triple: String,
    pub capabilities: String,
    pub max_concurrency: i32,
    pub in_flight: i32,
    pub available_capacity: i32,
    pub registered_at: UniversalTimestamp,
    pub last_heartbeat_at: UniversalTimestamp,
    pub owner_key_id: Option<UniversalUuid>,
    /// CLOACINA-T-1027: the agent's total CPU (millicores) and memory
    /// (bytes), as it reported them. `None` = it reported none.
    pub cpu_millis: Option<i64>,
    pub memory_bytes: Option<i64>,
    /// CLOACINA-T-1086: the agent's release, protocol number and plugin
    /// interface version, as it reported them. `None` = it reported none.
    pub agent_version: Option<String>,
    pub protocol_version: Option<i32>,
    pub plugin_interface_version: Option<i32>,
}

#[derive(Debug, Clone, Insertable, AsChangeset)]
#[diesel(table_name = fleet_agents)]
#[diesel(treat_none_as_null = true)]
pub struct NewUnifiedFleetAgent {
    pub agent_id: String,
    pub tenant_id: Option<String>,
    pub target_triple: String,
    pub capabilities: String,
    pub max_concurrency: i32,
    pub in_flight: i32,
    pub available_capacity: i32,
    pub registered_at: UniversalTimestamp,
    pub last_heartbeat_at: UniversalTimestamp,
    pub owner_key_id: Option<UniversalUuid>,
    /// CLOACINA-T-1027: the agent's total CPU (millicores) and memory
    /// (bytes), as it reported them. `None` = it reported none.
    pub cpu_millis: Option<i64>,
    pub memory_bytes: Option<i64>,
    /// CLOACINA-T-1086: as in [`UnifiedFleetAgent`].
    pub agent_version: Option<String>,
    pub protocol_version: Option<i32>,
    pub plugin_interface_version: Option<i32>,
}

/// One agent pool of a tenant (CLOACINA-T-1021). `settings` is a JSON object;
/// the server owns its shape.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = agent_pools)]
pub struct UnifiedAgentPool {
    pub tenant_id: String,
    pub pool: String,
    pub settings: String,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Clone, Insertable)]
#[diesel(table_name = agent_pools)]
pub struct NewUnifiedAgentPool {
    pub tenant_id: String,
    pub pool: String,
    pub settings: String,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

// =====================================================================// Unified Audit Event Models (CLOACINA-T-1024)
// =====================================================================
/// One audit row: who did what, when, in which tenant. `detail` is a JSON
/// object as text.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = audit_events)]
pub struct UnifiedAuditEvent {
    pub id: i64,
    pub created_at: UniversalTimestamp,
    pub tenant_id: Option<String>,
    pub actor_key_id: String,
    pub actor_key_name: String,
    pub actor_identity: Option<String>,
    pub action: String,
    pub target_kind: String,
    pub target: Option<String>,
    pub outcome: String,
    pub detail: String,
}

#[derive(Debug, Clone, Insertable)]
#[diesel(table_name = audit_events)]
pub struct NewUnifiedAuditEvent {
    pub created_at: UniversalTimestamp,
    pub tenant_id: Option<String>,
    pub actor_key_id: String,
    pub actor_key_name: String,
    pub actor_identity: Option<String>,
    pub action: String,
    pub target_kind: String,
    pub target: Option<String>,
    pub outcome: String,
    pub detail: String,
}

// =====================================================================// Unified Schedule Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = schedules)]
pub struct UnifiedSchedule {
    pub id: UniversalUuid,
    pub schedule_type: String,
    pub workflow_name: String,
    pub enabled: UniversalBool,
    pub cron_expression: Option<String>,
    pub timezone: Option<String>,
    pub catchup_policy: Option<String>,
    pub start_date: Option<UniversalTimestamp>,
    pub end_date: Option<UniversalTimestamp>,
    pub trigger_name: Option<String>,
    pub poll_interval_ms: Option<i32>,
    pub allow_concurrent: Option<UniversalBool>,
    pub next_run_at: Option<UniversalTimestamp>,
    pub last_run_at: Option<UniversalTimestamp>,
    pub last_poll_at: Option<UniversalTimestamp>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    /// Transient operator pause (CLOACI-T-0749). Distinct from `enabled`: a
    /// paused schedule is not fired by the scheduler but is otherwise intact.
    pub paused: UniversalBool,
    pub paused_at: Option<UniversalTimestamp>,
    /// CLOACI-I-0116: fully-resolved bound instance params (JSON object) +
    /// human instance name; both None for anonymous schedules.
    pub params: Option<String>,
    pub instance_name: Option<String>,
    /// CLOACINA-T-1020: the most active runs of a cron schedule; None = not
    /// declared.
    pub max_active_runs: Option<i32>,
    /// CLOACINA-T-1020: the range of a backfill row, as JSON; None on every
    /// other row.
    pub backfill: Option<String>,
    /// CLOACINA-T-1077: why the last poll of a trigger gave no answer (no
    /// agent, no answer in time, a refusal, the trigger's error); None after
    /// a poll that answered fire or skip, and on every other row.
    pub last_poll_error: Option<String>,
    /// CLOACINA-T-1307: the cursor of a trigger, as JSON text; None when the
    /// trigger has none, and on every other row.
    pub trigger_cursor: Option<String>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = schedules)]
pub struct NewUnifiedSchedule {
    pub id: UniversalUuid,
    pub schedule_type: String,
    pub workflow_name: String,
    pub enabled: UniversalBool,
    pub cron_expression: Option<String>,
    pub timezone: Option<String>,
    pub catchup_policy: Option<String>,
    pub start_date: Option<UniversalTimestamp>,
    pub end_date: Option<UniversalTimestamp>,
    pub trigger_name: Option<String>,
    pub poll_interval_ms: Option<i32>,
    pub allow_concurrent: Option<UniversalBool>,
    pub next_run_at: Option<UniversalTimestamp>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    // CLOACI-I-0116: named parameterized instance (None = anonymous).
    pub params: Option<String>,
    pub instance_name: Option<String>,
    // CLOACINA-T-1020: limit on active runs (None = not declared).
    pub max_active_runs: Option<i32>,
}

// =====================================================================// Unified Schedule Execution Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = schedule_executions)]
pub struct UnifiedScheduleExecution {
    pub id: UniversalUuid,
    pub schedule_id: UniversalUuid,
    pub workflow_execution_id: Option<UniversalUuid>,
    pub scheduled_time: Option<UniversalTimestamp>,
    pub claimed_at: Option<UniversalTimestamp>,
    pub context_hash: Option<String>,
    pub started_at: UniversalTimestamp,
    pub completed_at: Option<UniversalTimestamp>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    /// CLOACI-T-0926: durable recovery attempt count for this handoff.
    pub recovery_attempts: i32,
    /// CLOACI-T-0926: recovery service that owns the re-fire of this handoff.
    pub recovery_claimed_by: Option<UniversalUuid>,
    /// CLOACI-T-0926: last liveness beat from the claim owner.
    pub recovery_heartbeat_at: Option<UniversalTimestamp>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = schedule_executions)]
pub struct NewUnifiedScheduleExecution {
    pub id: UniversalUuid,
    pub schedule_id: UniversalUuid,
    pub workflow_execution_id: Option<UniversalUuid>,
    pub scheduled_time: Option<UniversalTimestamp>,
    pub claimed_at: Option<UniversalTimestamp>,
    pub context_hash: Option<String>,
    pub started_at: UniversalTimestamp,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

// =====================================================================// Workflow Registry Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = workflow_registry)]
pub struct UnifiedWorkflowRegistryEntry {
    pub id: UniversalUuid,
    pub created_at: UniversalTimestamp,
    pub data: UniversalBinary,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = workflow_registry)]
pub struct NewUnifiedWorkflowRegistryEntry {
    pub id: UniversalUuid,
    pub created_at: UniversalTimestamp,
    pub data: UniversalBinary,
}

// =====================================================================// Workflow Packages Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = workflow_packages)]
pub struct UnifiedWorkflowPackage {
    pub id: UniversalUuid,
    pub registry_id: UniversalUuid,
    pub package_name: String,
    pub version: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub metadata: String,
    pub storage_type: String,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    pub tenant_id: Option<String>,
    pub content_hash: String,
    pub superseded: UniversalBool,
    pub compiled_data: Option<UniversalBinary>,
    pub build_status: String,
    pub build_error: Option<String>,
    pub build_claimed_at: Option<UniversalTimestamp>,
    pub compiled_at: Option<UniversalTimestamp>,
    /// Transient operator pause (CLOACI-T-0749): blocks new executions of this
    /// workflow regardless of source. In-flight executions are unaffected.
    pub paused: UniversalBool,
    pub paused_at: Option<UniversalTimestamp>,
    /// CLOACINA-T-1074: the full metadata document (JSON) that a describe
    /// child of the compiler wrote. `None`: not described yet.
    pub metadata_document: Option<String>,
    /// The format version of the last describe, set also when it failed.
    pub metadata_document_version: Option<i32>,
    /// Why the last describe failed.
    pub describe_error: Option<String>,
    /// CLOACINA-T-1086: the plugin interface version of a Rust build, as the
    /// compiler that built it recorded. `None`: a Python package, or a build
    /// from before the column.
    pub plugin_interface_version: Option<i32>,
    /// CLOACINA-T-1085: the plugin interface version the row was checked
    /// for, with its one rebuild from kept source. `None`: not checked.
    pub interface_checked_for: Option<i32>,
    /// CLOACINA-T-1085: why the package needs a new publish, with the step.
    /// `None`: it needs nothing.
    pub needs_new_build: Option<String>,
    /// CLOACINA-T-1485: `[metadata.build]` of the package, as JSON. `None`:
    /// the package declares none, or came before the column.
    pub build_limits: Option<String>,
    /// CLOACINA-T-1499: the failed fetches of a maintenance build for the
    /// package since its last interface check.
    pub fetch_failures: i32,
    /// CLOACINA-T-1499: the package is not due for its interface check
    /// before this time. `None`: no fetch waits.
    pub fetch_retry_at: Option<UniversalTimestamp>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = workflow_packages)]
pub struct NewUnifiedWorkflowPackage {
    pub id: UniversalUuid,
    pub registry_id: UniversalUuid,
    pub package_name: String,
    pub version: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub metadata: String,
    pub storage_type: String,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
    pub tenant_id: Option<String>,
    pub content_hash: String,
    pub superseded: UniversalBool,
    pub compiled_data: Option<UniversalBinary>,
    pub build_status: String,
    pub build_error: Option<String>,
    pub build_claimed_at: Option<UniversalTimestamp>,
    pub compiled_at: Option<UniversalTimestamp>,
    /// CLOACINA-T-1485: `[metadata.build]` of the package, as JSON.
    pub build_limits: Option<String>,
}

// =====================================================================// Per-target artifacts (CLOACI-T-0780, multi-arch)
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = package_artifacts)]
pub struct PackageArtifact {
    pub id: UniversalUuid,
    pub package_name: String,
    pub version: String,
    pub tenant_id: Option<String>,
    pub target_triple: String,
    pub content_hash: String,
    pub compiled_data: UniversalBinary,
    pub created_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = package_artifacts)]
pub struct NewPackageArtifact {
    pub id: UniversalUuid,
    pub package_name: String,
    pub version: String,
    pub tenant_id: Option<String>,
    pub target_triple: String,
    pub content_hash: String,
    pub compiled_data: UniversalBinary,
    pub created_at: UniversalTimestamp,
}

// =====================================================================// Execution version pins (CLOACINA-T-1018)
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = workflow_execution_package_pins)]
pub struct WorkflowExecutionPackagePin {
    pub workflow_execution_id: UniversalUuid,
    pub package_name: String,
    pub package_id: UniversalUuid,
    pub version: String,
    pub created_at: UniversalTimestamp,
}

// =====================================================================// Bundled constructor providers (CLOACI-T-0836, hermetic packaged workflows)
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = package_providers)]
pub struct PackageProvider {
    pub id: UniversalUuid,
    pub package_name: String,
    pub version: String,
    pub tenant_id: Option<String>,
    pub provider_name: String,
    pub provider_version: String,
    pub content_hash: String,
    pub provider_data: UniversalBinary,
    pub created_at: UniversalTimestamp,
    /// CLOACI-T-0908: `None` = the primary build (arch-neutral for wasm, the
    /// compiler host's arch for native); `Some(triple)` = a per-arch NATIVE build.
    pub target_triple: Option<String>,
    /// `"wasm"` (arch-neutral) or `"native"` (per-arch host cdylib).
    pub runtime: String,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = package_providers)]
pub struct NewPackageProvider {
    pub id: UniversalUuid,
    pub package_name: String,
    pub version: String,
    pub tenant_id: Option<String>,
    pub provider_name: String,
    pub provider_version: String,
    pub content_hash: String,
    pub provider_data: UniversalBinary,
    pub created_at: UniversalTimestamp,
    pub target_triple: Option<String>,
    pub runtime: String,
}

// =====================================================================// Signing Key Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = signing_keys)]
pub struct UnifiedSigningKey {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    pub key_name: String,
    pub encrypted_private_key: UniversalBinary,
    pub public_key: UniversalBinary,
    pub key_fingerprint: String,
    pub created_at: UniversalTimestamp,
    pub revoked_at: Option<UniversalTimestamp>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = signing_keys)]
pub struct NewUnifiedSigningKey {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    pub key_name: String,
    pub encrypted_private_key: UniversalBinary,
    pub public_key: UniversalBinary,
    pub key_fingerprint: String,
    pub created_at: UniversalTimestamp,
}

// =====================================================================// Secrets Models (CLOACI-I-0133 / T-0857)
// =====================================================================
/// Per-tenant data key (DEK) wrapped by the server KEK (envelope encryption, D-7).
///
/// `wrapped_dek` is the 32-byte DEK encrypted under the server KEK via
/// AES-256-GCM (`nonce || ciphertext || tag`). It is only ever unwrapped
/// server-side; the plaintext DEK never leaves memory.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = tenant_data_keys)]
pub struct TenantDataKey {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    pub wrapped_dek: UniversalBinary,
    pub created_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = tenant_data_keys)]
pub struct NewTenantDataKey {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    pub wrapped_dek: UniversalBinary,
    pub created_at: UniversalTimestamp,
}

/// An encrypted, tenant-scoped named-field secret.
///
/// `field_names` is plaintext metadata (a JSON array of the field names only —
/// never the values). `encrypted_fields` is the `{field: value}` JSON encrypted
/// under the tenant DEK (`nonce || ciphertext || tag`). Plaintext field values
/// exist only transiently in memory during an internal resolve.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = secrets)]
pub struct Secret {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    pub name: String,
    pub field_names: String,
    pub encrypted_fields: UniversalBinary,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = secrets)]
pub struct NewSecret {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    pub name: String,
    pub field_names: String,
    pub encrypted_fields: UniversalBinary,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

// =====================================================================// Trusted Key Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = trusted_keys)]
pub struct UnifiedTrustedKey {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    pub key_fingerprint: String,
    pub public_key: UniversalBinary,
    pub key_name: Option<String>,
    pub trusted_at: UniversalTimestamp,
    pub revoked_at: Option<UniversalTimestamp>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = trusted_keys)]
pub struct NewUnifiedTrustedKey {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    pub key_fingerprint: String,
    pub public_key: UniversalBinary,
    pub key_name: Option<String>,
    pub trusted_at: UniversalTimestamp,
}

// =====================================================================// Key Trust ACL Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = key_trust_acls)]
pub struct UnifiedKeyTrustAcl {
    pub id: UniversalUuid,
    pub parent_org_id: UniversalUuid,
    pub child_org_id: UniversalUuid,
    pub granted_at: UniversalTimestamp,
    pub revoked_at: Option<UniversalTimestamp>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = key_trust_acls)]
pub struct NewUnifiedKeyTrustAcl {
    pub id: UniversalUuid,
    pub parent_org_id: UniversalUuid,
    pub child_org_id: UniversalUuid,
    pub granted_at: UniversalTimestamp,
}

// =====================================================================// Package Signature Models
// =====================================================================
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = package_signatures)]
pub struct UnifiedPackageSignature {
    pub id: UniversalUuid,
    pub package_hash: String,
    pub key_fingerprint: String,
    pub signature: UniversalBinary,
    pub signed_at: UniversalTimestamp,
    pub org_id: Option<UniversalUuid>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = package_signatures)]
pub struct NewUnifiedPackageSignature {
    pub id: UniversalUuid,
    pub package_hash: String,
    pub key_fingerprint: String,
    pub signature: UniversalBinary,
    pub signed_at: UniversalTimestamp,
    pub org_id: Option<UniversalUuid>,
}

// =====================================================================// Conversion to Domain Models
// =====================================================================// Since unified models use Universal* types directly, conversion to domain
// models is straightforward - mostly just field-by-field mapping.

use crate::models::context::DbContext;
use crate::models::execution_event::ExecutionEvent;
use crate::models::key_trust_acl::KeyTrustAcl;
use crate::models::package_signature::PackageSignature;
use crate::models::recovery_event::RecoveryEvent;
use crate::models::schedule::{Schedule, ScheduleExecution};
use crate::models::signing_key::SigningKey;
use crate::models::task_execution::TaskExecution;
use crate::models::task_execution_metadata::TaskExecutionMetadata;
use crate::models::trusted_key::TrustedKey;
use crate::models::workflow_execution::WorkflowExecutionRecord;
use crate::models::workflow_packages::WorkflowPackage;
use crate::models::workflow_registry::WorkflowRegistryEntry;

impl From<UnifiedDbContext> for DbContext {
    fn from(u: UnifiedDbContext) -> Self {
        DbContext {
            id: u.id,
            value: u.value,
            created_at: u.created_at,
            updated_at: u.updated_at,
        }
    }
}

impl From<UnifiedWorkflowExecution> for WorkflowExecutionRecord {
    fn from(u: UnifiedWorkflowExecution) -> Self {
        WorkflowExecutionRecord {
            id: u.id,
            workflow_name: u.workflow_name,
            workflow_version: u.workflow_version,
            status: u.status,
            context_id: u.context_id,
            started_at: u.started_at,
            completed_at: u.completed_at,
            error_details: u.error_details,
            recovery_attempts: u.recovery_attempts,
            last_recovery_at: u.last_recovery_at,
            paused_at: u.paused_at,
            pause_reason: u.pause_reason,
            created_at: u.created_at,
            updated_at: u.updated_at,
            trigger_origin: u.trigger_origin,
            priority_asked: u.priority_asked,
            priority: u.priority,
        }
    }
}

impl From<UnifiedTaskExecution> for TaskExecution {
    fn from(u: UnifiedTaskExecution) -> Self {
        TaskExecution {
            id: u.id,
            workflow_execution_id: u.workflow_execution_id,
            task_name: u.task_name,
            status: u.status,
            started_at: u.started_at,
            completed_at: u.completed_at,
            attempt: u.attempt,
            max_attempts: u.max_attempts,
            error_details: u.error_details,
            trigger_rules: u.trigger_rules,
            task_configuration: u.task_configuration,
            retry_at: u.retry_at,
            last_error: u.last_error,
            recovery_attempts: u.recovery_attempts,
            last_recovery_at: u.last_recovery_at,
            sub_status: u.sub_status,
            claimed_by: u.claimed_by,
            heartbeat_at: u.heartbeat_at,
            waiting_since: u.waiting_since,
            artifact_fetch_wait_since: u.artifact_fetch_wait_since,
            pool: u.pool,
            cpu_request_millis: u.cpu_request_millis,
            memory_request_bytes: u.memory_request_bytes,
            fleet_agent_id: u.fleet_agent_id,
            fleet_dispatch_id: u.fleet_dispatch_id,
            fleet_packet_row_id: u.fleet_packet_row_id,
            created_at: u.created_at,
            updated_at: u.updated_at,
            workflow_priority: u.workflow_priority,
            task_priority: u.task_priority,
            fleet_dispatch_claimed_by: u.fleet_dispatch_claimed_by,
            task_priority_asked: u.task_priority_asked,
            wait_reason: u.wait_reason,
            wait_message: u.wait_message,
        }
    }
}

impl From<UnifiedTaskExecutionMetadata> for TaskExecutionMetadata {
    fn from(u: UnifiedTaskExecutionMetadata) -> Self {
        TaskExecutionMetadata {
            id: u.id,
            task_execution_id: u.task_execution_id,
            workflow_execution_id: u.workflow_execution_id,
            task_name: u.task_name,
            context_id: u.context_id,
            context_size_bytes: u.context_size_bytes,
            created_at: u.created_at,
            updated_at: u.updated_at,
        }
    }
}

impl From<UnifiedRecoveryEvent> for RecoveryEvent {
    fn from(u: UnifiedRecoveryEvent) -> Self {
        RecoveryEvent {
            id: u.id,
            workflow_execution_id: u.workflow_execution_id,
            task_execution_id: u.task_execution_id,
            recovery_type: u.recovery_type,
            recovered_at: u.recovered_at,
            details: u.details,
            created_at: u.created_at,
            updated_at: u.updated_at,
        }
    }
}

impl From<UnifiedExecutionEvent> for ExecutionEvent {
    fn from(u: UnifiedExecutionEvent) -> Self {
        ExecutionEvent {
            id: u.id,
            workflow_execution_id: u.workflow_execution_id,
            task_execution_id: u.task_execution_id,
            event_type: u.event_type,
            event_data: u.event_data,
            worker_id: u.worker_id,
            created_at: u.created_at,
            sequence_num: u.sequence_num,
            request_id: u.request_id,
            runner_id: u.runner_id,
            tenant_id: u.tenant_id,
        }
    }
}

impl From<UnifiedWorkflowRegistryEntry> for WorkflowRegistryEntry {
    fn from(u: UnifiedWorkflowRegistryEntry) -> Self {
        WorkflowRegistryEntry {
            id: u.id,
            created_at: u.created_at,
            data: u.data.into_inner(),
        }
    }
}

impl From<UnifiedWorkflowPackage> for WorkflowPackage {
    fn from(u: UnifiedWorkflowPackage) -> Self {
        WorkflowPackage {
            id: u.id,
            registry_id: u.registry_id,
            package_name: u.package_name,
            version: u.version,
            description: u.description,
            author: u.author,
            metadata: u.metadata,
            storage_type: u.storage_type.parse().unwrap(),
            created_at: u.created_at,
            updated_at: u.updated_at,
            tenant_id: u.tenant_id,
            content_hash: u.content_hash,
            superseded: u.superseded.0,
            compiled_data: u.compiled_data.map(|b| b.into_inner()),
            build_status: u.build_status,
            build_error: u.build_error,
            build_claimed_at: u.build_claimed_at,
            compiled_at: u.compiled_at,
        }
    }
}

impl From<UnifiedSigningKey> for SigningKey {
    fn from(u: UnifiedSigningKey) -> Self {
        SigningKey {
            id: u.id,
            org_id: u.org_id,
            key_name: u.key_name,
            encrypted_private_key: u.encrypted_private_key.into_inner(),
            public_key: u.public_key.into_inner(),
            key_fingerprint: u.key_fingerprint,
            created_at: u.created_at,
            revoked_at: u.revoked_at,
        }
    }
}

impl From<UnifiedTrustedKey> for TrustedKey {
    fn from(u: UnifiedTrustedKey) -> Self {
        TrustedKey {
            id: u.id,
            org_id: u.org_id,
            key_fingerprint: u.key_fingerprint,
            public_key: u.public_key.into_inner(),
            key_name: u.key_name,
            trusted_at: u.trusted_at,
            revoked_at: u.revoked_at,
        }
    }
}

impl From<UnifiedKeyTrustAcl> for KeyTrustAcl {
    fn from(u: UnifiedKeyTrustAcl) -> Self {
        KeyTrustAcl {
            id: u.id,
            parent_org_id: u.parent_org_id,
            child_org_id: u.child_org_id,
            granted_at: u.granted_at,
            revoked_at: u.revoked_at,
        }
    }
}

impl From<UnifiedPackageSignature> for PackageSignature {
    fn from(u: UnifiedPackageSignature) -> Self {
        PackageSignature {
            id: u.id,
            package_hash: u.package_hash,
            key_fingerprint: u.key_fingerprint,
            signature: u.signature.into_inner(),
            signed_at: u.signed_at,
            org_id: u.org_id,
        }
    }
}

impl From<UnifiedSchedule> for Schedule {
    fn from(u: UnifiedSchedule) -> Self {
        Schedule {
            id: u.id,
            schedule_type: u.schedule_type,
            workflow_name: u.workflow_name,
            enabled: u.enabled,
            cron_expression: u.cron_expression,
            timezone: u.timezone,
            catchup_policy: u.catchup_policy,
            start_date: u.start_date,
            end_date: u.end_date,
            trigger_name: u.trigger_name,
            poll_interval_ms: u.poll_interval_ms,
            allow_concurrent: u.allow_concurrent,
            next_run_at: u.next_run_at,
            last_run_at: u.last_run_at,
            last_poll_at: u.last_poll_at,
            created_at: u.created_at,
            updated_at: u.updated_at,
            paused: u.paused,
            paused_at: u.paused_at,
            params: u.params,
            instance_name: u.instance_name,
            max_active_runs: u.max_active_runs,
            backfill: u.backfill,
            last_poll_error: u.last_poll_error,
            trigger_cursor: u.trigger_cursor,
        }
    }
}

impl From<UnifiedScheduleExecution> for ScheduleExecution {
    fn from(u: UnifiedScheduleExecution) -> Self {
        ScheduleExecution {
            id: u.id,
            schedule_id: u.schedule_id,
            workflow_execution_id: u.workflow_execution_id,
            scheduled_time: u.scheduled_time,
            claimed_at: u.claimed_at,
            context_hash: u.context_hash,
            started_at: u.started_at,
            completed_at: u.completed_at,
            created_at: u.created_at,
            updated_at: u.updated_at,
            recovery_attempts: u.recovery_attempts,
            recovery_claimed_by: u.recovery_claimed_by,
            recovery_heartbeat_at: u.recovery_heartbeat_at,
        }
    }
}

// =====================================================================// Computation Graph State Models
// =====================================================================
#[derive(Debug, Queryable, Selectable)]
#[diesel(table_name = accumulator_checkpoints)]
pub struct UnifiedAccumulatorCheckpoint {
    pub id: UniversalUuid,
    pub graph_name: String,
    pub accumulator_name: String,
    pub checkpoint_data: UniversalBinary,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = accumulator_checkpoints)]
pub struct NewUnifiedAccumulatorCheckpoint {
    pub id: UniversalUuid,
    pub graph_name: String,
    pub accumulator_name: String,
    pub checkpoint_data: UniversalBinary,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Queryable, Selectable)]
#[diesel(table_name = accumulator_boundaries)]
pub struct UnifiedAccumulatorBoundary {
    pub id: UniversalUuid,
    pub graph_name: String,
    pub accumulator_name: String,
    pub boundary_data: UniversalBinary,
    pub sequence_number: i64,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = accumulator_boundaries)]
pub struct NewUnifiedAccumulatorBoundary {
    pub id: UniversalUuid,
    pub graph_name: String,
    pub accumulator_name: String,
    pub boundary_data: UniversalBinary,
    pub sequence_number: i64,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Queryable, Selectable)]
#[diesel(table_name = reactor_state)]
pub struct UnifiedReactorState {
    pub id: UniversalUuid,
    pub graph_name: String,
    pub cache_data: UniversalBinary,
    pub dirty_flags: UniversalBinary,
    pub sequential_queue: Option<UniversalBinary>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = reactor_state)]
pub struct NewUnifiedReactorState {
    pub id: UniversalUuid,
    pub graph_name: String,
    pub cache_data: UniversalBinary,
    pub dirty_flags: UniversalBinary,
    pub sequential_queue: Option<UniversalBinary>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Queryable, Selectable)]
#[diesel(table_name = state_accumulator_buffers)]
pub struct UnifiedStateAccumulatorBuffer {
    pub id: UniversalUuid,
    pub graph_name: String,
    pub accumulator_name: String,
    pub buffer_data: UniversalBinary,
    pub capacity: i32,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = state_accumulator_buffers)]
pub struct NewUnifiedStateAccumulatorBuffer {
    pub id: UniversalUuid,
    pub graph_name: String,
    pub accumulator_name: String,
    pub buffer_data: UniversalBinary,
    pub capacity: i32,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

// =====================================================================// Reactor Owner Address Models (CLOACI-T-0851 / A-0012 Amendment 3)
// =====================================================================
/// Where to reach the replica that owns a reactor. A ROUTING HINT ONLY — the
/// advisory lock in `computation_graph::reactor_lock_key` is the sole authority
/// on ownership; a stale row here may cost a wasted redirect, never a wrong
/// ownership decision.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = reactor_owner_addresses)]
pub struct UnifiedReactorOwnerAddress {
    pub tenant_id: Option<String>,
    pub reactor_name: String,
    pub address: String,
    pub claimed_at: UniversalTimestamp,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = reactor_owner_addresses)]
pub struct NewUnifiedReactorOwnerAddress {
    pub tenant_id: Option<String>,
    pub reactor_name: String,
    pub address: String,
    pub claimed_at: UniversalTimestamp,
}
