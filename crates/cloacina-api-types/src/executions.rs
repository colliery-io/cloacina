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

//! Execution API types: start workflows and read the status of executions.

use serde::{Deserialize, Serialize};

/// Request body for `POST /tenants/{tenant_id}/workflows/{name}/execute`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecuteRequest {
    /// Optional JSON context to pass to the workflow.
    #[serde(default)]
    pub context: Option<serde_json::Value>,
    /// The workflow priority that this execution asks for: an integer from 0
    /// (the highest) to 10. With none, the execution gets the priority that
    /// the workflow declares, or 5. The server does not refuse a priority
    /// above the limit of the caller. The execution gets the limit, and the
    /// answer says so in `priority` and `priority_notice`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
}

/// `202 Accepted` body for a scheduled workflow execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecuteResponse {
    /// UUID of the scheduled execution.
    pub execution_id: String,
    /// The name of the workflow that the execution runs.
    pub workflow_name: String,
    /// The tenant of the execution.
    pub tenant_id: String,
    /// Always `"scheduled"` at accept time.
    pub status: String,
    /// The workflow priority of the execution: the one asked for and the one
    /// given. `null` from a server before priorities.
    #[serde(default)]
    pub priority: Option<crate::priority::PriorityGrant>,
    /// Present when the given priority is lower than the one asked for. It is
    /// one sentence: what the caller asked for, what the server gives, and
    /// why.
    #[serde(default)]
    pub priority_notice: Option<String>,
}

/// Query string for `GET /tenants/{tenant_id}/executions`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema, utoipa::IntoParams))]
#[cfg_attr(feature = "openapi", into_params(parameter_in = Query))]
pub struct ListExecutionsQuery {
    /// Only executions with this status, for example `Failed`. The match is
    /// exact.
    pub status: Option<String>,
    /// Only executions of the workflow with this name.
    pub workflow: Option<String>,
    /// The largest number of rows to give, from 1 to 1000. The default is 100.
    pub limit: Option<i64>,
    /// The number of rows to skip before the first row. The default is 0.
    pub offset: Option<i64>,
    /// Only executions whose id starts with these hex digits. The prefix
    /// can have dashes where the id has them; case does not matter. 1 to 32
    /// digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_prefix: Option<String>,
    /// Only executions that started at or after this RFC 3339 time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Only executions that started before this RFC 3339 time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// `true`: only executions with a task that waits (see `waiting_task`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<bool>,
}

/// One row in the executions list.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionSummary {
    /// Execution UUID.
    pub id: String,
    /// The name of the workflow that the execution runs.
    pub workflow_name: String,
    /// The status of the execution, for example `Pending`, `Running`,
    /// `Completed`, `Failed` or `Cancelled`.
    pub status: String,
    /// RFC 3339 timestamp.
    pub started_at: String,
    /// RFC 3339 timestamp; `null` while the execution runs.
    pub completed_at: Option<String>,
    /// What started the execution. `"manual"`: an operator started it with
    /// the REST execute endpoint, or fired a trigger by hand. `null`: a cron
    /// schedule, a trigger or a reactor started it. The UI marks a manual
    /// execution with a "manual" pill.
    #[serde(default)]
    pub trigger_origin: Option<String>,
    /// The schedule that started the execution, as in the execution detail
    /// (CLOACINA-T-1612). `null` for a manual execution, for an execution
    /// that no schedule started, and from an older server.
    #[serde(default)]
    pub trigger: Option<ExecutionTrigger>,
    /// The workflow priority of the execution: asked and given.
    /// `null` for an execution from before priorities.
    #[serde(default)]
    pub priority: Option<crate::priority::PriorityGrant>,
    /// The task of the execution that failed first, with its error. `null`
    /// when no task failed, and from an older server.
    #[serde(default)]
    pub failed_task: Option<ExecutionFailedTask>,
    /// The task of the execution that has waited longest, with why it waits.
    /// `null` when no task waits, and from an older server.
    #[serde(default)]
    pub waiting_task: Option<ExecutionWaitingTask>,
}

/// The failed task of a row of the executions list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionFailedTask {
    /// Task execution UUID.
    pub id: String,
    /// Task identifier within the workflow.
    pub task_name: String,
    /// The error message of the task's last failed attempt, when present.
    pub last_error: Option<String>,
}

/// The waiting task of a row of the executions list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionWaitingTask {
    /// Task execution UUID.
    pub id: String,
    /// Task identifier within the workflow.
    pub task_name: String,
    /// Why the task waits.
    pub wait_reason: TaskWaitReason,
    /// How many tasks of the execution wait, this one included.
    pub waiting_tasks: u64,
}

/// `GET /tenants/{tenant_id}/executions/{id}` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionDetail {
    /// The tenant of the execution.
    pub tenant_id: String,
    /// The UUID of the execution.
    pub execution_id: String,
    /// The status of the execution, for example `Running` or `Completed`.
    pub status: String,
    /// What started the execution, as in a row of the executions list.
    /// `"manual"`: an operator started it with the REST execute endpoint, or
    /// fired a trigger by hand. `null`: a cron schedule, a trigger or a
    /// reactor started it, or code did.
    #[serde(default)]
    pub trigger_origin: Option<String>,
    /// The schedule that started the execution (CLOACINA-T-1568). `null` for
    /// a manual execution and for an execution that no schedule started.
    #[serde(default)]
    pub trigger: Option<ExecutionTrigger>,
    /// The workflow priority of the execution: asked and given.
    /// `null` for an execution from before priorities.
    #[serde(default)]
    pub priority: Option<crate::priority::PriorityGrant>,
    /// The package versions the execution runs on, with the source of each
    /// (CLOACINA-T-1372). Empty for an execution that is not of a package,
    /// or from before version pins.
    #[serde(default)]
    pub packages: Vec<ExecutionPackage>,
}

/// The schedule that started an execution (CLOACINA-T-1568), as it was at
/// that time. It stays after a delete of the schedule (CLOACINA-T-1640). The
/// fields have the names of the trigger list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionTrigger {
    /// Schedule UUID. `GET /tenants/{tenant_id}/triggers/{name}` takes it as
    /// `name` for a `cron` or `trigger` schedule that exists.
    pub id: String,
    /// `cron`, `trigger` or `backfill`.
    pub schedule_type: String,
    /// The workflow that the schedule starts.
    pub workflow_name: String,
    /// The cron expression of a `cron` schedule.
    pub cron_expression: Option<String>,
    /// The name of the trigger of the schedule. `null` for a `cron` schedule
    /// that no named trigger declares.
    pub trigger_name: Option<String>,
}

/// One package version an execution runs on (CLOACINA-T-1372).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionPackage {
    /// The name of the package.
    pub package_name: String,
    /// The version of the package.
    pub version: String,
    /// Package UUID of the version.
    pub package_id: String,
    /// Where the version came from. Absent when its `package.toml` has no
    /// source, or when the server no longer stores the version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::workflows::PackageSource>,
}

/// `POST /tenants/{tenant_id}/executions/{exec_id}/cancel` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CancelExecutionResponse {
    /// The tenant of the execution.
    pub tenant_id: String,
    /// The UUID of the execution.
    pub execution_id: String,
    /// The status of the execution after the call: `Cancelled`, or the
    /// status of an execution that ended before the call.
    pub status: String,
    /// `true` when this call cancelled the execution. `false` when the
    /// execution had ended (`Completed`, `Failed` or `Cancelled`) and nothing
    /// changed.
    pub cancelled: bool,
    /// How many tasks of the execution this call moved to `Cancelled`: the
    /// ones that waited and the ones that ran.
    pub tasks_cancelled: u64,
    /// How many of those tasks ran on an agent that the server told to stop
    /// them.
    pub agents_told: u64,
}

/// One row in the execution event log.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionEvent {
    /// Event UUID.
    pub id: String,
    /// The type of the event, for example `task_started` or
    /// `workflow_completed`.
    pub event_type: String,
    /// JSON-encoded additional data for the event; `null` when absent.
    pub event_data: Option<String>,
    /// Local name of the task of this event. The server finds it from the
    /// `task_execution_id` of the event. `null` for an event of the workflow
    /// (e.g. `workflow_completed`), or when the server cannot find the task.
    pub task_name: Option<String>,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// The order of the event in the execution. The number only goes up.
    pub sequence_num: i64,
}

/// `GET /tenants/{tenant_id}/executions/{id}/events` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionEventsResponse {
    /// The tenant of the execution.
    pub tenant_id: String,
    /// The UUID of the execution.
    pub execution_id: String,
    /// The events of the execution, in `sequence_num` order.
    pub events: Vec<ExecutionEvent>,
}

/// One per-task row of an execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskExecutionDetail {
    /// Task execution UUID.
    pub id: String,
    /// Task identifier within the workflow.
    pub task_name: String,
    /// The task's status: `NotStarted`, `Ready`, `Running`, `Completed`,
    /// `Failed`, `Skipped` or `Cancelled` in this release. `Cancelled`: a
    /// person cancelled the execution before the task ended. The set is
    /// open: a newer server can send another value, and a client shows it as
    /// it is.
    pub status: String,
    /// RFC 3339 timestamp; `null` until the task starts.
    pub started_at: Option<String>,
    /// RFC 3339 timestamp; `null` while the task runs.
    pub completed_at: Option<String>,
    /// The number of the attempt that the row holds now, from 1.
    pub attempt: i32,
    /// The largest number of attempts that the task gets.
    pub max_attempts: i32,
    /// Creation time of the row (RFC 3339). Always present. It is a
    /// fallback "start" when `started_at` is null, because some runner
    /// configurations do not set it.
    pub created_at: String,
    /// Time of the last update of the row (RFC 3339). Always present. It is a
    /// fallback "end".
    pub updated_at: String,
    /// `sub_status` qualifier (e.g. deferral), when present.
    pub sub_status: Option<String>,
    /// The error message of the last failed attempt, when present.
    pub last_error: Option<String>,
    /// Details of the task's end, when present: the traceback of a failed
    /// Python task, the reason of a skipped or abandoned task.
    pub error_details: Option<String>,
    /// Serialized size in bytes of the context the task returned; `null`
    /// when the task has saved no context.
    #[serde(default)]
    pub context_size_bytes: Option<i64>,
    /// URL of this attempt's logs in the operator's log stack, when the
    /// server has a log URL template (`--task-log-url-template`).
    pub log_url: Option<String>,
    /// The error of each failed attempt, oldest first; empty when no attempt
    /// failed. The last entry of a failed task is the
    /// error in `last_error` and `error_details`.
    #[serde(default)]
    pub attempt_errors: Vec<TaskAttemptErrorDetail>,
    /// Why the task waits, while the fleet puts it off. `null` when it does
    /// not wait, from when the server places it on an agent or it starts, and
    /// after it ends.
    #[serde(default)]
    pub wait_reason: Option<TaskWaitReason>,
}

/// Why a task waits: a short code and the same in words.
///
/// The codes are an open set: a client shows an unknown code with its
/// message. The codes of this release: `plugin_interface`, `no_agent`,
/// `platform`, `too_large`, `no_capacity`, `agent_refused`,
/// `artifact_fetch`, `dispatch_retry`, `secret_keys`, `pool_at_max`,
/// `tenant_agent_limit`, `task_not_loaded`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskWaitReason {
    /// A short code, for example `no_capacity`.
    pub code: String,
    /// The reason in words, with the tenant, the pool and the numbers.
    pub message: String,
}

impl TaskWaitReason {
    /// No agent of the task's tenant and pool loads the package's plugin
    /// interface version.
    pub const PLUGIN_INTERFACE: &'static str = "plugin_interface";
    /// No live agent of the task's tenant and pool.
    pub const NO_AGENT: &'static str = "no_agent";
    /// Agents of the pool, but none on a platform that the package has a build
    /// for.
    pub const PLATFORM: &'static str = "platform";
    /// The task requests more CPU or memory than any agent of the pool holds.
    pub const TOO_LARGE: &'static str = "too_large";
    /// Agents of the pool can run the task; none has a free slot or room for
    /// its requests now.
    pub const NO_CAPACITY: &'static str = "no_capacity";
    /// The agent that got the task refused it, because the agent is full or
    /// stops.
    pub const AGENT_REFUSED: &'static str = "agent_refused";
    /// The agent could not fetch the package artifact.
    pub const ARTIFACT_FETCH: &'static str = "artifact_fetch";
    /// The server could not read the tasks in flight or the builds of the
    /// package, or write the placement. It tries again.
    pub const DISPATCH_RETRY: &'static str = "dispatch_retry";
    /// The execution of the task binds a secret, and its agent has no
    /// one-time key left. The agent adds keys at its next heartbeat.
    pub const SECRET_KEYS: &'static str = "secret_keys";
    /// The task's pool is at its `max_agents`, and the autoscaler holds back
    /// the agents its waiting work needs.
    pub const POOL_AT_MAX: &'static str = "pool_at_max";
    /// The task's tenant is at its agent limit, and the autoscaler holds back
    /// the agents its pool `default` needs.
    pub const TENANT_AGENT_LIMIT: &'static str = "tenant_agent_limit";

    /// The process that schedules the execution has not loaded the code of the
    /// task. For example, the crate or the package has a different name now.
    pub const TASK_NOT_LOADED: &'static str = "task_not_loaded";

    /// Every code of this release.
    pub const CODES: &'static [&'static str] = &[
        Self::PLUGIN_INTERFACE,
        Self::NO_AGENT,
        Self::PLATFORM,
        Self::TOO_LARGE,
        Self::NO_CAPACITY,
        Self::AGENT_REFUSED,
        Self::ARTIFACT_FETCH,
        Self::DISPATCH_RETRY,
        Self::SECRET_KEYS,
        Self::POOL_AT_MAX,
        Self::TENANT_AGENT_LIMIT,
        Self::TASK_NOT_LOADED,
    ];

    /// The codes the autoscaler writes: a scale-up held back by a max.
    pub const HELD_BACK: &'static [&'static str] = &[Self::POOL_AT_MAX, Self::TENANT_AGENT_LIMIT];

    /// The dispatcher's codes that a held-back code explains: a put-off with
    /// one of them keeps a held-back code, and the autoscaler writes over
    /// them.
    pub const EXPLAINED_BY_A_MAX: &'static [&'static str] = &[Self::NO_CAPACITY, Self::NO_AGENT];

    /// A reason with this code and message.
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

/// The error of one failed attempt of a task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskAttemptErrorDetail {
    /// The attempt that failed, from 1.
    pub attempt: i32,
    /// The error message of the attempt.
    pub message: String,
    /// The details of the failure (a Python traceback), at most 16 KiB; a
    /// cut keeps the end.
    pub details: Option<String>,
    /// RFC 3339 timestamp of the failure.
    pub failed_at: String,
}

/// `GET /tenants/{tenant_id}/executions/{id}/tasks` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionTasksResponse {
    /// The tenant of the execution.
    pub tenant_id: String,
    /// The UUID of the execution.
    pub execution_id: String,
    /// One row for each task, in the byte order of the full task name.
    pub tasks: Vec<TaskExecutionDetail>,
}

/// The end of what one attempt of a task wrote on stdout and stderr, as one
/// stream. The server keeps it for a task that ran in a worker process of an
/// agent.
#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskAttemptOutputDetail {
    /// The attempt, from 1.
    pub attempt: i32,
    /// The last bytes of the output, at most the server's
    /// `--task-output-max-bytes` (256 KiB by default). The exact values of
    /// the attempt's own secrets are `***` when the agent masks them.
    pub output: String,
    /// How many bytes the attempt wrote in all.
    pub total_bytes: i64,
    /// `true` when `output` is not the whole stream: its start was cut.
    pub cut: bool,
    /// RFC 3339 timestamp of when the server stored the output.
    pub recorded_at: String,
}

impl std::fmt::Debug for TaskAttemptOutputDetail {
    /// The sizes only: the output is task data.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskAttemptOutputDetail")
            .field("attempt", &self.attempt)
            .field("output_bytes", &self.output.len())
            .field("total_bytes", &self.total_bytes)
            .field("cut", &self.cut)
            .field("recorded_at", &self.recorded_at)
            .finish()
    }
}

/// `GET /tenants/{tenant_id}/executions/{id}/tasks/{task_id}/output`
/// response: the stored output of each attempt of the task, in attempt
/// order. Empty for a task whose output the server did not keep.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskOutputResponse {
    /// The tenant of the execution.
    pub tenant_id: String,
    /// The UUID of the execution.
    pub execution_id: String,
    /// The UUID of the task execution.
    pub task_id: String,
    /// The stored output of each attempt, in attempt order.
    pub attempts: Vec<TaskAttemptOutputDetail>,
}

/// Query of the task output route.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::IntoParams))]
#[cfg_attr(feature = "openapi", into_params(parameter_in = Query))]
pub struct TaskOutputQuery {
    /// Only this attempt.
    pub attempt: Option<i32>,
}

/// `GET /tenants/{tenant_id}/executions/{id}/context` response: the stored
/// context values of an execution (CLOACINA-T-1507).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExecutionContextResponse {
    /// The tenant of the execution.
    pub tenant_id: String,
    /// The UUID of the execution.
    pub execution_id: String,
    /// The context of the execution. Until the execution ends, it is the
    /// context the execution started with. When it ends, it is the context
    /// of the task that ended last. `null` when the execution has no stored
    /// context.
    pub context: Option<StoredContext>,
    /// The context that each task returned, in task name order. A task
    /// that has not ended has no row.
    pub tasks: Vec<TaskContextDetail>,
    /// The largest context, in bytes, that the answer gives with its values.
    pub max_context_bytes: i64,
    /// The largest sum of context sizes, in bytes, that one answer gives
    /// with their values.
    pub max_total_bytes: i64,
}

/// The context that one task returned.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskContextDetail {
    /// The task execution id: the `id` of the task in the task list of the
    /// execution.
    pub task_id: String,
    /// The name of the task in the workflow.
    pub task_name: String,
    /// The context of the task's last attempt. `null` when the task returned
    /// an empty context.
    pub context: Option<StoredContext>,
}

/// One stored context.
#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct StoredContext {
    /// The values of the context, a JSON object. The server puts
    /// `{"$redacted": "<reason>"}` in place of each value that it does not
    /// give. `null` when `truncated` is `true`.
    pub value: Option<serde_json::Value>,
    /// The size of the stored context in bytes.
    pub size_bytes: i64,
    /// `true` when the answer does not give the values: the context is
    /// larger than `max_context_bytes`, or the answer reached
    /// `max_total_bytes`.
    pub truncated: bool,
    /// The JSON pointer (RFC 6901) of each value that the server replaced
    /// with a `$redacted` marker.
    pub redacted: Vec<String>,
}

impl std::fmt::Debug for StoredContext {
    /// The sizes only: the values are task data.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredContext")
            .field("size_bytes", &self.size_bytes)
            .field("truncated", &self.truncated)
            .field("redacted", &self.redacted)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1166: a task row reads with `Cancelled` and with a status
    /// this client does not know.
    #[test]
    fn a_task_row_reads_any_status() {
        for status in ["Cancelled", "SomeLaterStatus"] {
            let row: TaskExecutionDetail = serde_json::from_value(serde_json::json!({
                "id": "00000000-0000-0000-0000-000000000001",
                "task_name": "t::p::w::a",
                "status": status,
                "started_at": null,
                "completed_at": null,
                "attempt": 1,
                "max_attempts": 1,
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z",
                "sub_status": null,
                "last_error": null,
                "error_details": null,
                "log_url": null,
            }))
            .unwrap();
            assert_eq!(row.status, status);
        }
    }

    #[test]
    fn the_cancel_answer_round_trips() {
        let answer = CancelExecutionResponse {
            tenant_id: "acme".into(),
            execution_id: "00000000-0000-0000-0000-000000000001".into(),
            status: "Cancelled".into(),
            cancelled: true,
            tasks_cancelled: 3,
            agents_told: 1,
        };
        let back: CancelExecutionResponse =
            serde_json::from_value(serde_json::to_value(&answer).unwrap()).unwrap();
        assert_eq!(back.status, "Cancelled");
        assert!(back.cancelled);
        assert_eq!((back.tasks_cancelled, back.agents_told), (3, 1));
    }
}
