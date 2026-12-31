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

//! Unified Workflow Execution DAL with runtime backend selection
//!
//! All state transitions are transactional: one transaction writes the status
//! update and the execution event. If either write fails, the transaction
//! rolls back both.

use super::DAL;
use super::models::{
    NewUnifiedExecutionEvent, NewUnifiedWorkflowExecution, UnifiedWorkflowExecution,
};
use crate::database::schema::unified::{delivery_outbox, execution_events, workflow_executions};
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::error::ValidationError;
use crate::models::execution_event::ExecutionEventType;
use crate::models::workflow_execution::{NewWorkflowExecution, WorkflowExecutionRecord};
use crate::run_alerts::{self, RunOutcome};
use diesel::prelude::*;

/// Statuses after which a workflow execution never changes again.
#[cfg_attr(not(feature = "server-internal"), doc(hidden))] // Not API: the engine uses it.
pub const TERMINAL_EXECUTION_STATUSES: [&str; 3] = ["Completed", "Failed", "Cancelled"];

/// Filter for `WorkflowExecutionDAL::list_filtered`. CLOACINA-T-0594 /
/// API-02: it fixes a bug where the REST route silently dropped the
/// `--status` and `--workflow_name` query params.
#[derive(Debug, Clone, Default)]
pub struct ExecutionListFilter {
    /// Filter by status (e.g. `Pending`, `Running`, `Completed`, `Failed`).
    /// `None` means no status filter.
    pub status: Option<String>,
    /// Filter by exact workflow name. `None` means no name filter.
    pub workflow_name: Option<String>,
    /// Only executions whose id starts with these characters
    /// (CLOACINA-T-1575).
    pub id_prefix: Option<IdPrefix>,
    /// Only executions that started at or after this time (CLOACINA-T-1575).
    pub started_since: Option<UniversalTimestamp>,
    /// Only executions that started before this time (CLOACINA-T-1575).
    pub started_until: Option<UniversalTimestamp>,
    /// Only executions with a task that waits (CLOACINA-T-1575).
    pub waiting: bool,
    /// SQL `LIMIT`. The caller must bound it (the route checks
    /// `limit <= 1000`). The DAL trusts the value that it gets.
    pub limit: i64,
    /// SQL `OFFSET`.
    pub offset: i64,
}

/// The first characters of an execution id, as the range of ids that start
/// with them (CLOACINA-T-1575). Both backends store an id as 16 bytes and
/// compare ids byte by byte. So the range holds the ids of the prefix, and a
/// lookup reads the primary key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdPrefix {
    first: uuid::Uuid,
    last: uuid::Uuid,
}

impl IdPrefix {
    /// Reads a prefix: 1 to 32 hex digits, with or without the dashes of an
    /// id, in either case. The error says what is wrong in words.
    ///
    /// # Errors
    ///
    /// Returns an error text when the prefix has no hex digit, or more than 32 hex digits.
    /// Also returns an error text when it has a character that is not a hex digit or a dash.
    pub fn parse(prefix: &str) -> Result<Self, String> {
        let digits: String = prefix.chars().filter(|c| *c != '-').collect();
        if digits.is_empty() {
            return Err("an id prefix needs at least one hex digit".to_string());
        }
        if digits.len() > 32 {
            return Err("an id prefix has at most 32 hex digits".to_string());
        }
        if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("an id prefix holds only hex digits and dashes".to_string());
        }
        let pad = |fill: char| {
            let mut hex = digits.to_ascii_lowercase();
            hex.extend(std::iter::repeat_n(fill, 32 - digits.len()));
            uuid::Uuid::parse_str(&hex).map_err(|e| e.to_string())
        };
        Ok(Self {
            first: pad('0')?,
            last: pad('f')?,
        })
    }

    /// The first id of the range.
    pub fn first(&self) -> UniversalUuid {
        UniversalUuid(self.first)
    }

    /// The last id of the range.
    pub fn last(&self) -> UniversalUuid {
        UniversalUuid(self.last)
    }
}

/// The failed task of an execution in the list (CLOACINA-T-1575).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedFailedTask {
    /// The id of the failed task execution.
    pub task_id: UniversalUuid,
    /// The name of the failed task.
    pub task_name: String,
    /// The task's last error.
    pub last_error: Option<String>,
}

/// The waiting task of an execution in the list (CLOACINA-T-1575).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedWaitingTask {
    /// The id of the waiting task execution.
    pub task_id: UniversalUuid,
    /// The name of the waiting task.
    pub task_name: String,
    /// The wait reason code.
    pub wait_reason: String,
    /// The wait reason in words.
    pub wait_message: Option<String>,
    /// How many tasks of the execution wait, this one included.
    pub waiting_tasks: usize,
}

/// One execution of the list, with its failed task and its waiting task
/// (CLOACINA-T-1575).
#[derive(Debug, Clone)]
pub struct ListedExecution {
    /// The record of the workflow execution.
    pub execution: WorkflowExecutionRecord,
    /// The task that failed first, when one failed.
    pub failed_task: Option<ListedFailedTask>,
    /// The task that has waited longest, when one waits.
    pub waiting_task: Option<ListedWaitingTask>,
}

/// A page of the list and the count of all executions of the filter
/// (CLOACINA-T-1575).
#[derive(Debug, Clone)]
pub struct ExecutionListPage {
    /// The executions of this page.
    pub executions: Vec<ListedExecution>,
    /// The count of all executions that match the filter.
    pub total: i64,
}

/// A task row that the list reads. The columns: execution id, task id,
/// name, status, last error, completed at, wait reason, wait message, and the
/// time the task waits from.
type ListedTaskRow = (
    UniversalUuid,
    UniversalUuid,
    String,
    String,
    Option<String>,
    Option<UniversalTimestamp>,
    Option<String>,
    Option<String>,
    Option<UniversalTimestamp>,
);

/// The failed task and the waiting task of each execution, from its task
/// rows. The failed task is the one that ended first; the waiting task is the
/// one that has waited longest. Ties go to the task name.
fn listed_tasks(
    rows: Vec<ListedTaskRow>,
) -> std::collections::HashMap<UniversalUuid, (Option<ListedFailedTask>, Option<ListedWaitingTask>)>
{
    type Failed = (Option<UniversalTimestamp>, ListedFailedTask);
    type Waiting = (Option<UniversalTimestamp>, ListedWaitingTask);
    let mut failed: std::collections::HashMap<UniversalUuid, Failed> = Default::default();
    let mut waiting: std::collections::HashMap<UniversalUuid, Waiting> = Default::default();
    let mut waiting_count: std::collections::HashMap<UniversalUuid, usize> = Default::default();
    // `None` (a time not set) sorts after every time.
    let earlier = |a: &Option<UniversalTimestamp>,
                   a_name: &str,
                   b: &Option<UniversalTimestamp>,
                   b_name: &str| {
        let key = |t: &Option<UniversalTimestamp>| (t.is_none(), t.map(|t| t.0));
        (key(a), a_name) < (key(b), b_name)
    };
    for (execution, task_id, task_name, status, last_error, completed_at, reason, message, since) in
        rows
    {
        if status == "Failed" {
            let candidate = ListedFailedTask {
                task_id,
                task_name: task_name.clone(),
                last_error,
            };
            match failed.get(&execution) {
                Some((at, held)) if !earlier(&completed_at, &task_name, at, &held.task_name) => {}
                _ => {
                    failed.insert(execution, (completed_at, candidate));
                }
            }
        }
        if let Some(code) = reason {
            *waiting_count.entry(execution).or_default() += 1;
            let candidate = ListedWaitingTask {
                task_id,
                task_name: task_name.clone(),
                wait_reason: code,
                wait_message: message,
                waiting_tasks: 0,
            };
            match waiting.get(&execution) {
                Some((at, held)) if !earlier(&since, &task_name, at, &held.task_name) => {}
                _ => {
                    waiting.insert(execution, (since, candidate));
                }
            }
        }
    }
    let mut out: std::collections::HashMap<_, (Option<_>, Option<_>)> = Default::default();
    for (execution, (_, task)) in failed {
        out.entry(execution).or_default().0 = Some(task);
    }
    for (execution, (_, mut task)) in waiting {
        task.waiting_tasks = waiting_count.get(&execution).copied().unwrap_or(1);
        out.entry(execution).or_default().1 = Some(task);
    }
    out
}

/// The run statuses a pause moves to `Paused`.
const PAUSABLE_RUN_STATUSES: [&str; 2] = ["Pending", "Running"];

/// The run statuses a cancel moves to `Cancelled` (CLOACINA-T-1166).
pub(crate) const CANCELLABLE_RUN_STATUSES: [&str; 3] = ["Pending", "Running", "Paused"];

/// The task statuses of a task that has not ended: a run cancel moves them
/// to `Cancelled` (CLOACINA-T-1166).
pub(crate) const OPEN_TASK_STATUSES: [&str; 3] = ["NotStarted", "Ready", "Running"];

/// A fleet dispatch that a run cancel ended (CLOACINA-T-1166). The caller
/// tells the agent that has the packet to stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoppedDispatch {
    /// The task the dispatch ran.
    pub task_execution_id: UniversalUuid,
    /// The agent the fleet placed the task on.
    pub agent_id: String,
    /// The dispatch the agent stops.
    pub dispatch_id: String,
    /// The outbox row of the packet, when the dispatch has one.
    pub packet_row_id: Option<i64>,
}

/// What a run cancel did ([`WorkflowExecutionDAL::cancel_run`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCancel {
    /// The run's status before the call.
    pub previous_status: String,
    /// `true` when the run moved to `Cancelled`; `false` when it had ended.
    pub cancelled: bool,
    /// How many tasks moved to `Cancelled`.
    pub tasks_cancelled: usize,
    /// The fleet dispatches of the run that were open.
    pub stopped_dispatches: Vec<StoppedDispatch>,
}

/// The package version whose runs a cancel ends, and why.
struct PackageCancel {
    name: String,
    version: String,
    reason: String,
}

/// Data access layer for workflow execution operations with runtime backend selection.
#[derive(Clone)]
pub struct WorkflowExecutionDAL<'a> {
    dal: &'a DAL,
}

impl<'a> WorkflowExecutionDAL<'a> {
    /// Creates a `WorkflowExecutionDAL` that uses the given `DAL`.
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Creates a new workflow execution record in the database.
    ///
    /// This operation is transactional: one transaction writes the workflow
    /// record and the execution event.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn create(
        &self,
        new_execution: NewWorkflowExecution,
    ) -> Result<WorkflowExecutionRecord, ValidationError> {
        use crate::database::WriteTransaction;

        let execution: UnifiedWorkflowExecution = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                let id = UniversalUuid::new_v4();
                let now = UniversalTimestamp::now();

                let unified_new = NewUnifiedWorkflowExecution {
                    id,
                    workflow_name: new_execution.workflow_name,
                    workflow_version: new_execution.workflow_version,
                    status: new_execution.status,
                    context_id: new_execution.context_id,
                    started_at: now,
                    created_at: now,
                    updated_at: now,
                    // CLOACINA-T-1045: a row made here asks for nothing and
                    // gets the column default, 5.
                    priority_asked: None,
                    priority: None,
                };

                // Insert workflow record
                diesel::insert_into(workflow_executions::table)
                    .values(&unified_new)
                    .execute(conn)?;

                // Retrieve the created record
                let execution: UnifiedWorkflowExecution =
                    workflow_executions::table.find(id).first(conn)?;

                // Insert execution event for workflow start
                let event = NewUnifiedExecutionEvent {
                    id: UniversalUuid::new_v4(),
                    workflow_execution_id: execution.id,
                    task_execution_id: None,
                    event_type: ExecutionEventType::WorkflowStarted.as_str().to_string(),
                    event_data: None,
                    worker_id: None,
                    created_at: now,
                    request_id: None,
                    runner_id: None,
                    tenant_id: None,
                };
                diesel::insert_into(execution_events::table)
                    .values(&event)
                    .execute(conn)?;

                Ok(execution)
            })
        })?;

        Ok(execution.into())
    }

    /// Gets a workflow execution by its id.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no workflow execution has this id.
    pub async fn get_by_id(
        &self,
        id: UniversalUuid,
    ) -> Result<WorkflowExecutionRecord, ValidationError> {
        let execution: UnifiedWorkflowExecution = crate::interact_on_backend!(self.dal, |conn| {
            workflow_executions::table.find(id).first(conn)
        })?;

        Ok(execution.into())
    }

    /// Gets the workflow executions whose status is `Pending` or `Running`.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn get_active_executions(
        &self,
    ) -> Result<Vec<WorkflowExecutionRecord>, ValidationError> {
        let executions: Vec<UnifiedWorkflowExecution> =
            crate::interact_on_backend!(self.dal, |conn| {
                workflow_executions::table
                    .filter(workflow_executions::status.eq_any(vec!["Pending", "Running"]))
                    .load(conn)
            })?;

        Ok(executions.into_iter().map(Into::into).collect())
    }

    /// Writes `status` as the status of a workflow execution, and writes now as its `updated_at`.
    ///
    /// An execution that has ended (`Completed`, `Failed`, `Cancelled`) stays
    /// as it is.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn update_status(
        &self,
        id: UniversalUuid,
        status: &str,
    ) -> Result<(), ValidationError> {
        let status = status.to_string();
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                workflow_executions::table.find(id).filter(
                    workflow_executions::status.ne_all(TERMINAL_EXECUTION_STATUSES.to_vec()),
                ),
            )
            .set((
                workflow_executions::status.eq(status),
                workflow_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;

        Ok(())
    }

    /// Moves a workflow execution from `Pending` to `Running`, and writes now
    /// as its `updated_at` (CLOACINA-T-1633).
    ///
    /// An execution in each other status stays as it is. An executor calls
    /// this when it starts a task. The scheduler chose that task while the
    /// execution was active. A pause, a cancel or the end of the execution
    /// can come before this write. This write must not undo it.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn mark_running(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                workflow_executions::table
                    .find(id)
                    .filter(workflow_executions::status.eq("Pending")),
            )
            .set((
                workflow_executions::status.eq("Running"),
                workflow_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;

        Ok(())
    }

    /// Set the trigger origin of a workflow execution (CLOACINA-T-0776). The REST
    /// routes that start a run call it right after the create, to mark an
    /// operator run as `"manual"`. It is best-effort metadata: a failure does
    /// not stop the run.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn set_trigger_origin(
        &self,
        id: UniversalUuid,
        origin: &str,
    ) -> Result<(), ValidationError> {
        let origin = origin.to_string();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(workflow_executions::table.find(id))
                .set(workflow_executions::trigger_origin.eq(origin))
                .execute(conn)
        })?;

        Ok(())
    }

    /// Marks a workflow execution as completed.
    ///
    /// This operation is transactional: one transaction writes the status
    /// update and the execution event.
    ///
    /// When the server switched on run-finished notices for completed runs
    /// (`run_alerts`), the same transaction also writes the notice row.
    ///
    /// An execution that has ended stays as it is. A `Paused` one completes:
    /// the pause came while the last task ended, and the run has no more work.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn mark_completed(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        self.mark_completed_with_notice(id, run_alerts::is_enabled(RunOutcome::Completed))
            .await
    }

    async fn mark_completed_with_notice(
        &self,
        id: UniversalUuid,
        notice: bool,
    ) -> Result<(), ValidationError> {
        use crate::database::WriteTransaction;

        let tenant = self.dal.database.schema().map(str::to_string);
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Only a run that has not ended — prevents duplicate
                // WorkflowCompleted events when two scheduler ticks race. A
                // cancelled run stays cancelled (CLOACINA-T-1166).
                let rows = diesel::update(workflow_executions::table.find(id).filter(
                    workflow_executions::status.ne_all(TERMINAL_EXECUTION_STATUSES.to_vec()),
                ))
                .set((
                    workflow_executions::status.eq("Completed"),
                    workflow_executions::completed_at.eq(Some(now)),
                    workflow_executions::updated_at.eq(now),
                ))
                .execute(conn)?;

                // Only insert event if we actually transitioned
                if rows > 0 {
                    let event = NewUnifiedExecutionEvent {
                        id: UniversalUuid::new_v4(),
                        workflow_execution_id: id,
                        task_execution_id: None,
                        event_type: ExecutionEventType::WorkflowCompleted.as_str().to_string(),
                        event_data: None,
                        worker_id: None,
                        created_at: now,
                        request_id: None,
                        runner_id: None,
                        tenant_id: None,
                    };
                    diesel::insert_into(execution_events::table)
                        .values(&event)
                        .execute(conn)?;
                    if notice {
                        diesel::insert_into(delivery_outbox::table)
                            .values(&run_alerts::outbox_row(
                                id,
                                RunOutcome::Completed,
                                tenant,
                                now,
                            ))
                            .execute(conn)?;
                    }
                }

                Ok(())
            })
        })?;

        Ok(())
    }

    /// Gets the `workflow_version` of the newest execution of `workflow_name`, by `started_at`.
    /// Returns `None` when the workflow has no execution.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn get_last_version(
        &self,
        workflow_name: &str,
    ) -> Result<Option<String>, ValidationError> {
        let workflow_name = workflow_name.to_string();
        let version: Option<String> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_executions::table
                .filter(workflow_executions::workflow_name.eq(workflow_name))
                .order(workflow_executions::started_at.desc())
                .select(workflow_executions::workflow_version)
                .first(conn)
                .optional()
        })?;

        Ok(version)
    }

    /// Marks a workflow execution as failed with an error reason.
    ///
    /// This operation is transactional: one transaction writes the status
    /// update and the execution event.
    ///
    /// When the server switched on run-finished notices for failed runs
    /// (`run_alerts`), the same transaction also writes the notice row.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn mark_failed(
        &self,
        id: UniversalUuid,
        reason: &str,
    ) -> Result<(), ValidationError> {
        self.mark_failed_with_notice(id, reason, run_alerts::is_enabled(RunOutcome::Failed))
            .await
    }

    async fn mark_failed_with_notice(
        &self,
        id: UniversalUuid,
        reason: &str,
        notice: bool,
    ) -> Result<(), ValidationError> {
        use crate::database::WriteTransaction;

        let reason = reason.to_string();
        let tenant = self.dal.database.schema().map(str::to_string);
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Only a run that has not ended — prevents duplicate
                // WorkflowFailed events when two scheduler ticks race. A
                // cancelled run stays cancelled (CLOACINA-T-1166).
                let rows = diesel::update(workflow_executions::table.find(id).filter(
                    workflow_executions::status.ne_all(TERMINAL_EXECUTION_STATUSES.to_vec()),
                ))
                .set((
                    workflow_executions::status.eq("Failed"),
                    workflow_executions::completed_at.eq(Some(now)),
                    workflow_executions::error_details.eq(&reason),
                    workflow_executions::updated_at.eq(now),
                ))
                .execute(conn)?;

                // Only insert event if we actually transitioned
                if rows > 0 {
                    let event_data = serde_json::json!({ "reason": reason }).to_string();
                    let event = NewUnifiedExecutionEvent {
                        id: UniversalUuid::new_v4(),
                        workflow_execution_id: id,
                        task_execution_id: None,
                        event_type: ExecutionEventType::WorkflowFailed.as_str().to_string(),
                        event_data: Some(event_data),
                        worker_id: None,
                        created_at: now,
                        request_id: None,
                        runner_id: None,
                        tenant_id: None,
                    };
                    diesel::insert_into(execution_events::table)
                        .values(&event)
                        .execute(conn)?;
                    if notice {
                        diesel::insert_into(delivery_outbox::table)
                            .values(&run_alerts::outbox_row(id, RunOutcome::Failed, tenant, now))
                            .execute(conn)?;
                    }
                }

                Ok(())
            })
        })?;

        Ok(())
    }

    /// Cancels a workflow execution ([`cancel_run`](Self::cancel_run)), and
    /// drops what the cancel did. A run that has ended, or that does not
    /// exist, stays as it is.
    ///
    /// # Errors
    ///
    /// Returns the errors of `cancel_run`.
    pub async fn cancel(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        self.cancel_run(id).await.map(|_| ())
    }

    /// Cancels a workflow execution (CLOACINA-T-1166), in one transaction:
    ///
    /// - a run that is `Pending`, `Running` or `Paused` goes `Cancelled`;
    /// - each of its tasks that has not ended (`NotStarted`, `Ready`,
    ///   `Running`) goes `Cancelled`, and loses its claim and its fleet
    ///   dispatch. The task writes that come later (a result, a retry, a
    ///   start) change nothing on a `Cancelled` task;
    /// - an execution event `workflow_cancelled`, and, when the server
    ///   switched on run-finished notices for cancelled runs
    ///   (`run_alerts`), the notice row.
    ///
    /// A run that has ended changes nothing: the answer has `cancelled:
    /// false` and its status. `None`: no run has the id.
    ///
    /// The answer lists the fleet dispatches that were open, so the caller
    /// can tell each agent to stop.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn cancel_run(
        &self,
        id: UniversalUuid,
    ) -> Result<Option<RunCancel>, ValidationError> {
        self.cancel_run_with_notice(id, run_alerts::is_enabled(RunOutcome::Cancelled))
            .await
    }

    #[cfg(test)]
    async fn cancel_with_notice(
        &self,
        id: UniversalUuid,
        notice: bool,
    ) -> Result<(), ValidationError> {
        self.cancel_run_with_notice(id, notice).await.map(|_| ())
    }

    async fn cancel_run_with_notice(
        &self,
        id: UniversalUuid,
        notice: bool,
    ) -> Result<Option<RunCancel>, ValidationError> {
        let outcomes = self.cancel_runs(vec![id], notice, None).await?;
        Ok(outcomes.into_iter().next())
    }

    /// Cancels each run of `ids` in one transaction, as
    /// [`cancel_run`](Self::cancel_run) says. Returns one [`RunCancel`] for
    /// each run that exists. With `package`, each run gets the reason as its
    /// error, and a run with a pin to a different version stays as it is.
    async fn cancel_runs(
        &self,
        mut ids: Vec<UniversalUuid>,
        notice: bool,
        package: Option<PackageCancel>,
    ) -> Result<Vec<RunCancel>, ValidationError> {
        use crate::database::WriteTransaction;
        use crate::database::schema::unified::{
            task_executions, workflow_execution_package_pins as pins,
        };

        // One order for each caller: two servers that cancel the same runs
        // wait for each other and do not deadlock.
        ids.sort_by_key(|id| id.0);
        let now = UniversalTimestamp::now();
        let tenant = self.dal.database.schema().map(str::to_string);
        let outcomes = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<Vec<RunCancel>, diesel::result::Error, _>(|conn| {
                let mut outcomes = Vec::with_capacity(ids.len());
                for id in ids {
                    // CLOACINA-T-1704: a no-change update locks the row before
                    // the read. The end of the run can not come between the
                    // read and the write.
                    let open = diesel::update(workflow_executions::table.find(id).filter(
                        workflow_executions::status.eq_any(CANCELLABLE_RUN_STATUSES.to_vec()),
                    ))
                    .set(workflow_executions::status.eq(workflow_executions::status))
                    .execute(conn)?;
                    let status: Option<String> = workflow_executions::table
                        .find(id)
                        .select(workflow_executions::status)
                        .first(conn)
                        .optional()?;
                    let Some(previous_status) = status else {
                        continue;
                    };
                    let on_other_version = match &package {
                        Some(package) if open > 0 => {
                            pins::table
                                .filter(pins::workflow_execution_id.eq(id))
                                .filter(pins::package_name.eq(&package.name))
                                .filter(pins::version.ne(&package.version))
                                .count()
                                .get_result::<i64>(conn)?
                                > 0
                        }
                        _ => false,
                    };
                    if open == 0 || on_other_version {
                        outcomes.push(RunCancel {
                            previous_status,
                            cancelled: false,
                            tasks_cancelled: 0,
                            stopped_dispatches: Vec::new(),
                        });
                        continue;
                    }
                    diesel::update(workflow_executions::table.find(id))
                        .set((
                            workflow_executions::status.eq("Cancelled"),
                            workflow_executions::completed_at.eq(Some(now)),
                            workflow_executions::updated_at.eq(now),
                        ))
                        .execute(conn)?;
                    if let Some(package) = &package {
                        diesel::update(workflow_executions::table.find(id))
                            .set(workflow_executions::error_details.eq(&package.reason))
                            .execute(conn)?;
                    }

                    type OpenTask = (UniversalUuid, Option<String>, Option<String>, Option<i64>);
                    let open: Vec<OpenTask> = task_executions::table
                        .filter(task_executions::workflow_execution_id.eq(id))
                        .filter(task_executions::status.eq_any(OPEN_TASK_STATUSES.to_vec()))
                        .select((
                            task_executions::id,
                            task_executions::fleet_agent_id,
                            task_executions::fleet_dispatch_id,
                            task_executions::fleet_packet_row_id,
                        ))
                        .load(conn)?;
                    let stopped_dispatches = open
                        .iter()
                        .filter_map(|(task, agent, dispatch, row)| match (agent, dispatch) {
                            (Some(agent_id), Some(dispatch_id)) => Some(StoppedDispatch {
                                task_execution_id: *task,
                                agent_id: agent_id.clone(),
                                dispatch_id: dispatch_id.clone(),
                                packet_row_id: *row,
                            }),
                            _ => None,
                        })
                        .collect();
                    let tasks_cancelled = diesel::update(
                        task_executions::table
                            .filter(task_executions::workflow_execution_id.eq(id))
                            .filter(task_executions::status.eq_any(OPEN_TASK_STATUSES.to_vec())),
                    )
                    .set((
                        task_executions::status.eq("Cancelled"),
                        task_executions::completed_at.eq(Some(now)),
                        task_executions::waiting_since.eq(None::<UniversalTimestamp>),
                        task_executions::wait_reason.eq(None::<String>),
                        task_executions::wait_message.eq(None::<String>),
                        task_executions::claimed_by.eq(None::<UniversalUuid>),
                        task_executions::heartbeat_at.eq(None::<UniversalTimestamp>),
                        task_executions::fleet_agent_id.eq(None::<String>),
                        task_executions::fleet_dispatch_id.eq(None::<String>),
                        task_executions::fleet_packet_row_id.eq(None::<i64>),
                        task_executions::fleet_dispatch_claimed_by.eq(None::<UniversalUuid>),
                        task_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;

                    let mut event_data = serde_json::json!({
                        "previous_status": previous_status,
                        "tasks_cancelled": tasks_cancelled,
                    });
                    if let Some(package) = &package {
                        event_data["reason"] = serde_json::json!(package.reason);
                    }
                    diesel::insert_into(execution_events::table)
                        .values(&NewUnifiedExecutionEvent {
                            id: UniversalUuid::new_v4(),
                            workflow_execution_id: id,
                            task_execution_id: None,
                            event_type: ExecutionEventType::WorkflowCancelled.as_str().to_string(),
                            event_data: Some(event_data.to_string()),
                            worker_id: None,
                            created_at: now,
                            request_id: None,
                            runner_id: None,
                            tenant_id: None,
                        })
                        .execute(conn)?;
                    if notice {
                        diesel::insert_into(delivery_outbox::table)
                            .values(&run_alerts::outbox_row(
                                id,
                                RunOutcome::Cancelled,
                                tenant.clone(),
                                now,
                            ))
                            .execute(conn)?;
                    }

                    outcomes.push(RunCancel {
                        previous_status,
                        cancelled: true,
                        tasks_cancelled,
                        stopped_dispatches,
                    });
                }
                Ok(outcomes)
            })
        })?;

        Ok(outcomes)
    }

    /// The runs of a package version that have not ended (CLOACINA-T-1119).
    /// These are the executions with a pin to
    /// `(package_name, version)` (CLOACINA-T-1018). When the caller gives
    /// `workflow_name`, they are also the executions of it with no pin to
    /// any version of the package yet. The first task of such a run did not go
    /// out yet. While another version of the package is active, such a run
    /// goes to that version, so the answer leaves it out (CLOACINA-T-1745).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a query fails.
    pub async fn open_package_runs(
        &self,
        package_name: &str,
        version: &str,
        workflow_name: Option<&str>,
    ) -> Result<Vec<UniversalUuid>, ValidationError> {
        use crate::database::schema::unified::{
            workflow_execution_package_pins as pins, workflow_packages,
        };
        use crate::database::universal_types::UniversalBool;

        let (name, ver) = (package_name.to_string(), version.to_string());
        let workflow = workflow_name.map(str::to_string);
        let ids = crate::interact_on_backend!(self.dal, |conn| {
            let is_open =
                || workflow_executions::status.ne_all(TERMINAL_EXECUTION_STATUSES.to_vec());
            let mut ids: Vec<UniversalUuid> = workflow_executions::table
                .filter(is_open())
                .filter(
                    workflow_executions::id.eq_any(
                        pins::table
                            .filter(pins::package_name.eq(&name))
                            .filter(pins::version.eq(&ver))
                            .select(pins::workflow_execution_id),
                    ),
                )
                .select(workflow_executions::id)
                .load(conn)?;
            if let Some(workflow) = &workflow {
                let no_pin: Vec<UniversalUuid> = workflow_executions::table
                    .filter(is_open())
                    .filter(workflow_executions::workflow_name.eq(workflow))
                    .filter(
                        workflow_executions::id.ne_all(
                            pins::table
                                .filter(pins::package_name.eq(&name))
                                .select(pins::workflow_execution_id),
                        ),
                    )
                    .select(workflow_executions::id)
                    .load(conn)?;
                // After the read of the runs: when no other version is
                // active now, none of these runs started on one.
                let other_active: i64 = workflow_packages::table
                    .filter(workflow_packages::package_name.eq(&name))
                    .filter(workflow_packages::version.ne(&ver))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .filter(workflow_packages::build_status.eq("success"))
                    .count()
                    .get_result(conn)?;
                if other_active == 0 {
                    ids.extend(no_pin);
                }
            }
            Ok::<_, diesel::result::Error>(ids)
        })?;
        Ok(ids)
    }

    /// Cancels the runs `ids` of a package version in one transaction, as
    /// [`cancel_run`](Self::cancel_run) does for one run, with `reason` as the
    /// error of each. A run that got a pin to a different version of the
    /// package after [`open_package_runs`](Self::open_package_runs) stays as
    /// it is.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn cancel_package_runs(
        &self,
        ids: &[UniversalUuid],
        package_name: &str,
        version: &str,
        reason: &str,
    ) -> Result<Vec<RunCancel>, ValidationError> {
        let package = PackageCancel {
            name: package_name.to_string(),
            version: version.to_string(),
            reason: reason.to_string(),
        };
        self.cancel_runs(
            ids.to_vec(),
            run_alerts::is_enabled(RunOutcome::Cancelled),
            Some(package),
        )
        .await
    }

    /// Pauses a workflow execution that is `Pending` or `Running`.
    ///
    /// Sets the workflow status to 'Paused', records the pause timestamp,
    /// and stores a reason for the pause when the caller gives one.
    ///
    /// This operation is transactional: one transaction writes the status
    /// update and the execution event.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::ExecutionFailed`] when the execution has another status. The message
    /// names that status, and the execution stays as it is.
    /// Returns an error when it cannot get a database connection, or when no workflow execution has this id.
    /// Also returns an error when a statement of the transaction fails.
    pub async fn pause(
        &self,
        id: UniversalUuid,
        reason: Option<&str>,
    ) -> Result<(), ValidationError> {
        use crate::database::WriteTransaction;

        let reason = reason.map(|r| r.to_string());
        let refused_in = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<Option<String>, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // CLOACINA-T-1704: the condition is in the write, so an end
                // that comes first stays.
                let rows =
                    diesel::update(workflow_executions::table.find(id).filter(
                        workflow_executions::status.eq_any(PAUSABLE_RUN_STATUSES.to_vec()),
                    ))
                    .set((
                        workflow_executions::status.eq("Paused"),
                        workflow_executions::paused_at.eq(Some(now)),
                        workflow_executions::pause_reason.eq(&reason),
                        workflow_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;
                if rows == 0 {
                    return workflow_executions::table
                        .find(id)
                        .select(workflow_executions::status)
                        .first(conn)
                        .map(Some);
                }

                // Insert execution event with pause reason
                let event_data = reason.map(|r| serde_json::json!({ "reason": r }).to_string());
                let event = NewUnifiedExecutionEvent {
                    id: UniversalUuid::new_v4(),
                    workflow_execution_id: id,
                    task_execution_id: None,
                    event_type: ExecutionEventType::WorkflowPaused.as_str().to_string(),
                    event_data,
                    worker_id: None,
                    created_at: now,
                    request_id: None,
                    runner_id: None,
                    tenant_id: None,
                };
                diesel::insert_into(execution_events::table)
                    .values(&event)
                    .execute(conn)?;

                Ok(None)
            })
        })?;

        match refused_in {
            None => Ok(()),
            Some(status) => Err(ValidationError::ExecutionFailed {
                message: format!(
                    "Cannot pause workflow with status '{status}'. Only 'Pending' or 'Running' workflows can be paused."
                ),
            }),
        }
    }

    /// Resumes a `Paused` workflow execution.
    ///
    /// Sets the workflow status back to 'Running' and clears the pause metadata.
    ///
    /// This operation is transactional: one transaction writes the status
    /// update and the execution event.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::ExecutionFailed`] when the execution has another status. The message
    /// names that status, and the execution stays as it is.
    /// Returns an error when it cannot get a database connection, or when no workflow execution has this id.
    /// Also returns an error when a statement of the transaction fails.
    pub async fn resume(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        use crate::database::WriteTransaction;

        let refused_in = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<Option<String>, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // CLOACINA-T-1704: the condition is in the write, so a cancel
                // that comes first stays.
                let rows = diesel::update(
                    workflow_executions::table
                        .find(id)
                        .filter(workflow_executions::status.eq("Paused")),
                )
                .set((
                    workflow_executions::status.eq("Running"),
                    workflow_executions::paused_at.eq(None::<UniversalTimestamp>),
                    workflow_executions::pause_reason.eq(None::<String>),
                    workflow_executions::updated_at.eq(now),
                ))
                .execute(conn)?;
                if rows == 0 {
                    return workflow_executions::table
                        .find(id)
                        .select(workflow_executions::status)
                        .first(conn)
                        .map(Some);
                }

                // Insert execution event
                let event = NewUnifiedExecutionEvent {
                    id: UniversalUuid::new_v4(),
                    workflow_execution_id: id,
                    task_execution_id: None,
                    event_type: ExecutionEventType::WorkflowResumed.as_str().to_string(),
                    event_data: None,
                    worker_id: None,
                    created_at: now,
                    request_id: None,
                    runner_id: None,
                    tenant_id: None,
                };
                diesel::insert_into(execution_events::table)
                    .values(&event)
                    .execute(conn)?;

                Ok(None)
            })
        })?;

        match refused_in {
            None => Ok(()),
            Some(status) => Err(ValidationError::ExecutionFailed {
                message: format!(
                    "Cannot resume workflow with status '{status}'. Only 'Paused' workflows can be resumed."
                ),
            }),
        }
    }

    /// Writes `final_context_id` as the `context_id` of a workflow execution.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn update_final_context(
        &self,
        id: UniversalUuid,
        final_context_id: UniversalUuid,
    ) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(workflow_executions::table.find(id))
                .set((
                    workflow_executions::context_id.eq(Some(final_context_id)),
                    workflow_executions::updated_at.eq(now),
                ))
                .execute(conn)
        })?;

        Ok(())
    }

    /// Gets up to `limit` workflow executions, newest `started_at` first.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn list_recent(
        &self,
        limit: i64,
    ) -> Result<Vec<WorkflowExecutionRecord>, ValidationError> {
        let executions: Vec<UnifiedWorkflowExecution> =
            crate::interact_on_backend!(self.dal, |conn| {
                workflow_executions::table
                    .order(workflow_executions::started_at.desc())
                    .limit(limit)
                    .load(conn)
            })?;

        Ok(executions.into_iter().map(Into::into).collect())
    }

    /// CLOACINA-T-0594 / API-02: filtered list endpoint. Supports
    /// `status` (e.g. "Failed", "Running") and `workflow_name`
    /// filters with bounded pagination. It replaces the old route-level
    /// `get_active_executions()` call that silently ignored the query
    /// string.
    ///
    /// CLOACINA-T-1575: also filters by id prefix, by start time and by a
    /// task that waits. It counts the executions of the filter. Each
    /// execution comes with its failed task and the task that waits. It
    /// makes three queries for any page size: the page, the count, and the
    /// tasks of the page.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when one of the three queries fails.
    pub async fn list_filtered(
        &self,
        filter: ExecutionListFilter,
    ) -> Result<ExecutionListPage, ValidationError> {
        use crate::database::schema::unified::task_executions;

        // The filter on one boxed query; the page and the count each take it.
        macro_rules! filtered {
            ($query:expr) => {{
                let mut query = $query;
                if let Some(ref status) = filter.status {
                    query = query.filter(workflow_executions::status.eq(status.clone()));
                }
                if let Some(ref name) = filter.workflow_name {
                    query = query.filter(workflow_executions::workflow_name.eq(name.clone()));
                }
                if let Some(prefix) = filter.id_prefix {
                    query = query.filter(
                        workflow_executions::id
                            .ge(prefix.first())
                            .and(workflow_executions::id.le(prefix.last())),
                    );
                }
                if let Some(since) = filter.started_since {
                    query = query.filter(workflow_executions::started_at.ge(since));
                }
                if let Some(until) = filter.started_until {
                    query = query.filter(workflow_executions::started_at.lt(until));
                }
                if filter.waiting {
                    query = query.filter(diesel::dsl::exists(
                        task_executions::table
                            .filter(
                                task_executions::workflow_execution_id.eq(workflow_executions::id),
                            )
                            .filter(task_executions::wait_reason.is_not_null()),
                    ));
                }
                query
            }};
        }

        let (executions, total, task_rows): (
            Vec<UnifiedWorkflowExecution>,
            i64,
            Vec<ListedTaskRow>,
        ) = crate::interact_on_backend!(self.dal, |conn| {
            let executions: Vec<UnifiedWorkflowExecution> =
                filtered!(workflow_executions::table.into_boxed())
                    .order((
                        workflow_executions::started_at.desc(),
                        workflow_executions::id.desc(),
                    ))
                    .limit(filter.limit)
                    .offset(filter.offset)
                    .load(conn)?;
            let total: i64 = filtered!(workflow_executions::table.into_boxed())
                .count()
                .get_result(conn)?;
            let ids: Vec<UniversalUuid> = executions.iter().map(|e| e.id).collect();
            let task_rows: Vec<ListedTaskRow> = if ids.is_empty() {
                Vec::new()
            } else {
                task_executions::table
                    .filter(task_executions::workflow_execution_id.eq_any(ids))
                    .filter(
                        task_executions::status
                            .eq("Failed")
                            .or(task_executions::wait_reason.is_not_null()),
                    )
                    .select((
                        task_executions::workflow_execution_id,
                        task_executions::id,
                        task_executions::task_name,
                        task_executions::status,
                        task_executions::last_error,
                        task_executions::completed_at,
                        task_executions::wait_reason,
                        task_executions::wait_message,
                        task_executions::waiting_since,
                    ))
                    .load(conn)?
            };
            Ok::<_, diesel::result::Error>((executions, total, task_rows))
        })?;

        let mut tasks = listed_tasks(task_rows);
        Ok(ExecutionListPage {
            executions: executions
                .into_iter()
                .map(|e| {
                    let (failed_task, waiting_task) = tasks.remove(&e.id).unwrap_or_default();
                    ListedExecution {
                        execution: e.into(),
                        failed_task,
                        waiting_task,
                    }
                })
                .collect(),
            total,
        })
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod run_alert_notice_tests {
    use super::*;
    use crate::run_alerts::{KIND, RECIPIENT, RunFinishedNotice};

    async fn unique_dal() -> DAL {
        let db = crate::database::test_database().await;
        DAL::new(db)
    }

    async fn running_execution(dal: &DAL) -> UniversalUuid {
        dal.workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "run-alert-notice-test".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id
    }

    async fn notices(dal: &DAL) -> Vec<RunFinishedNotice> {
        dal.delivery_outbox()
            .list_open_for_recipient(RECIPIENT, 10)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                assert_eq!(row.kind, KIND);
                assert_eq!(row.delivery_state, "pending");
                RunFinishedNotice::from_bytes(&row.payload).unwrap()
            })
            .collect()
    }

    #[tokio::test]
    async fn run_alert_notice_written_once_when_a_run_fails() {
        let dal = unique_dal().await;
        let id = running_execution(&dal).await;

        dal.workflow_execution()
            .mark_failed_with_notice(id, "1 task(s) failed", true)
            .await
            .unwrap();
        // The second call changes no row, so it writes no second notice.
        dal.workflow_execution()
            .mark_failed_with_notice(id, "1 task(s) failed", true)
            .await
            .unwrap();

        let found = notices(&dal).await;
        assert_eq!(
            found,
            vec![RunFinishedNotice::new(id.0, RunOutcome::Failed)]
        );
    }

    #[tokio::test]
    async fn run_alert_notice_written_when_a_run_completes() {
        let dal = unique_dal().await;
        let id = running_execution(&dal).await;

        dal.workflow_execution()
            .mark_completed_with_notice(id, true)
            .await
            .unwrap();

        let found = notices(&dal).await;
        assert_eq!(
            found,
            vec![RunFinishedNotice::new(id.0, RunOutcome::Completed)]
        );
    }

    #[tokio::test]
    async fn run_alert_notice_written_for_a_cancel_of_an_open_run_only() {
        let dal = unique_dal().await;
        let open = running_execution(&dal).await;
        let ended = running_execution(&dal).await;
        dal.workflow_execution()
            .mark_failed_with_notice(ended, "failed first", false)
            .await
            .unwrap();

        dal.workflow_execution()
            .cancel_with_notice(open, true)
            .await
            .unwrap();
        dal.workflow_execution()
            .cancel_with_notice(ended, true)
            .await
            .unwrap();

        let found = notices(&dal).await;
        assert_eq!(
            found,
            vec![RunFinishedNotice::new(open.0, RunOutcome::Cancelled)]
        );
        let record = dal.workflow_execution().get_by_id(open).await.unwrap();
        assert_eq!(record.status, "Cancelled");
    }

    #[tokio::test]
    async fn run_alert_notice_not_written_when_off() {
        let dal = unique_dal().await;
        let failed = running_execution(&dal).await;
        let completed = running_execution(&dal).await;
        let cancelled = running_execution(&dal).await;

        dal.workflow_execution()
            .mark_failed_with_notice(failed, "1 task(s) failed", false)
            .await
            .unwrap();
        dal.workflow_execution()
            .mark_completed_with_notice(completed, false)
            .await
            .unwrap();
        dal.workflow_execution()
            .cancel_with_notice(cancelled, false)
            .await
            .unwrap();

        assert!(notices(&dal).await.is_empty());
        assert_eq!(dal.delivery_outbox().count_open().await.unwrap(), 0);
    }
}

/// The cancel of a run (CLOACINA-T-1166).
#[cfg(all(test, feature = "sqlite"))]
mod run_cancel_tests {
    use super::*;
    use crate::models::task_execution::NewTaskExecution;

    async fn unique_dal() -> DAL {
        let db = crate::database::test_database().await;
        DAL::new(db)
    }

    async fn running_execution(dal: &DAL) -> UniversalUuid {
        dal.workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "run-cancel-test".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id
    }

    async fn task(dal: &DAL, run: UniversalUuid, name: &str, status: &str) -> UniversalUuid {
        dal.task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: run,
                task_name: name.into(),
                status: status.into(),
                attempt: 1,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap()
            .id
    }

    async fn status_of_run(dal: &DAL, run: UniversalUuid) -> String {
        dal.workflow_execution()
            .get_by_id(run)
            .await
            .unwrap()
            .status
    }

    /// Gap 1 of note n-1: the dispatcher starts no waiting task of a
    /// cancelled run.
    #[tokio::test]
    async fn the_waiting_set_leaves_out_the_tasks_of_a_cancelled_run() {
        let dal = unique_dal().await;
        let cancelled = running_execution(&dal).await;
        let open = running_execution(&dal).await;
        let waiting = task(&dal, cancelled, "t::p::w::waiting", "Ready").await;
        let other = task(&dal, open, "t::p::w::other", "Ready").await;

        dal.workflow_execution().cancel(cancelled).await.unwrap();

        let ids: Vec<UniversalUuid> = dal
            .task_execution()
            .get_waiting_for_dispatch()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert!(!ids.contains(&waiting), "a task of a cancelled run waits");
        assert!(ids.contains(&other), "the task of an open run is left out");
        let retry_ids: Vec<UniversalUuid> = dal
            .task_execution()
            .get_ready_for_retry()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert!(!retry_ids.contains(&waiting));
        assert!(retry_ids.contains(&other));
    }

    /// Gap 2 of note n-1: the completion of a run does not move a cancelled
    /// run to `Completed` or `Failed`.
    #[tokio::test]
    async fn a_cancelled_run_stays_cancelled_when_its_tasks_end() {
        let dal = unique_dal().await;
        let completes = running_execution(&dal).await;
        let fails = running_execution(&dal).await;
        dal.workflow_execution().cancel(completes).await.unwrap();
        dal.workflow_execution().cancel(fails).await.unwrap();

        dal.workflow_execution()
            .mark_completed(completes)
            .await
            .unwrap();
        dal.workflow_execution()
            .mark_failed(fails, "1 task(s) failed")
            .await
            .unwrap();

        assert_eq!(status_of_run(&dal, completes).await, "Cancelled");
        assert_eq!(status_of_run(&dal, fails).await, "Cancelled");
    }

    async fn status_of_task(dal: &DAL, task: UniversalUuid) -> String {
        dal.task_execution().get_by_id(task).await.unwrap().status
    }

    /// The cancel ends the run and each task that had not ended, in one
    /// transaction, and names the fleet dispatches that were open.
    #[tokio::test]
    async fn cancel_run_ends_the_run_and_its_open_tasks() {
        let dal = unique_dal().await;
        let run = running_execution(&dal).await;
        let done = task(&dal, run, "t::p::w::done", "Completed").await;
        let not_started = task(&dal, run, "t::p::w::later", "NotStarted").await;
        let ready = task(&dal, run, "t::p::w::ready", "Ready").await;
        let on_agent = task(&dal, run, "t::p::w::on_agent", "Ready").await;
        let runner = UniversalUuid::new_v4();
        dal.task_execution()
            .claim_for_runner(on_agent, runner)
            .await
            .unwrap();
        assert!(
            dal.task_execution()
                .mark_started_in_fleet_dispatch(on_agent, runner, "dispatch-1", 42)
                .await
                .unwrap()
        );
        assert!(
            dal.task_execution()
                .place_on_fleet_agent(on_agent, runner, "agent-1", None, None)
                .await
                .unwrap()
        );

        let outcome = dal.workflow_execution().cancel_run(run).await.unwrap();
        let outcome = outcome.expect("the run is there");
        assert!(outcome.cancelled);
        assert_eq!(outcome.previous_status, "Running");
        assert_eq!(outcome.tasks_cancelled, 3);
        assert_eq!(
            outcome.stopped_dispatches,
            vec![StoppedDispatch {
                task_execution_id: on_agent,
                agent_id: "agent-1".into(),
                dispatch_id: "dispatch-1".into(),
                packet_row_id: Some(42),
            }]
        );

        assert_eq!(status_of_run(&dal, run).await, "Cancelled");
        assert_eq!(status_of_task(&dal, done).await, "Completed");
        for t in [not_started, ready, on_agent] {
            let row = dal.task_execution().get_by_id(t).await.unwrap();
            assert_eq!(row.status, "Cancelled");
            assert!(row.completed_at.is_some());
            assert_eq!(row.claimed_by, None);
            assert_eq!(row.fleet_dispatch_id, None);
            assert_eq!(row.fleet_agent_id, None);
        }
        assert!(
            dal.task_execution()
                .check_workflow_completion(run)
                .await
                .unwrap()
        );
        let events = dal.execution_event().list_by_workflow(run).await.unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.event_type == ExecutionEventType::WorkflowCancelled.as_str()),
            "no workflow_cancelled event"
        );
    }

    /// CLOACINA-T-1748: two servers cancel the runs of a refused package at
    /// one time. Each run ends one time, with its open tasks. It has one event
    /// with the reason and one notice. One of the two servers gets the
    /// dispatch to stop.
    #[tokio::test]
    async fn the_cancel_of_the_runs_of_a_package_ends_each_run_once() {
        use crate::run_alerts::RECIPIENT;

        let dal = unique_dal().await;
        let on_agent = running_execution(&dal).await;
        let waits = running_execution(&dal).await;
        let ended = running_execution(&dal).await;
        dal.workflow_execution()
            .mark_completed_with_notice(ended, false)
            .await
            .unwrap();
        let sent = task(&dal, on_agent, "t::p::w::sent", "Ready").await;
        let waiting = task(&dal, waits, "t::p::w::waiting", "NotStarted").await;
        let runner = UniversalUuid::new_v4();
        let tasks = dal.task_execution();
        tasks.claim_for_runner(sent, runner).await.unwrap();
        assert!(
            tasks
                .place_on_fleet_agent(sent, runner, "agent-1", None, None)
                .await
                .unwrap()
        );
        assert!(
            tasks
                .mark_started_in_fleet_dispatch(sent, runner, "dispatch-1", 42)
                .await
                .unwrap()
        );

        let runs = dal.workflow_execution();
        let cancel = || {
            runs.cancel_runs(
                vec![on_agent, waits, ended],
                true,
                Some(PackageCancel {
                    name: "p".into(),
                    version: "1".into(),
                    reason: "the key was revoked".into(),
                }),
            )
        };
        let (first, second) = tokio::join!(cancel(), cancel());
        let outcomes: Vec<RunCancel> = first.unwrap().into_iter().chain(second.unwrap()).collect();

        assert_eq!(outcomes.iter().filter(|run| run.cancelled).count(), 2);
        let stopped: Vec<_> = outcomes
            .iter()
            .flat_map(|run| &run.stopped_dispatches)
            .collect();
        assert_eq!(stopped.len(), 1, "{stopped:?}");
        assert_eq!(stopped[0].dispatch_id, "dispatch-1");
        for (run, task) in [(on_agent, sent), (waits, waiting)] {
            let row = runs.get_by_id(run).await.unwrap();
            assert_eq!(row.status, "Cancelled");
            assert_eq!(row.error_details.as_deref(), Some("the key was revoked"));
            assert_eq!(status_of_task(&dal, task).await, "Cancelled");
            let events = dal.execution_event().list_by_workflow(run).await.unwrap();
            let cancels: Vec<_> = events
                .iter()
                .filter(|e| e.event_type == ExecutionEventType::WorkflowCancelled.as_str())
                .collect();
            assert_eq!(cancels.len(), 1);
            let data = cancels[0].event_data.as_deref().unwrap();
            assert!(data.contains("the key was revoked"), "{data}");
        }
        assert_eq!(status_of_run(&dal, ended).await, "Completed");
        let notices = dal
            .delivery_outbox()
            .list_open_for_recipient(RECIPIENT, 10)
            .await
            .unwrap();
        assert_eq!(notices.len(), 2);
    }

    /// A run that has ended, or that does not exist, stays as it is.
    #[tokio::test]
    async fn cancel_run_of_an_ended_run_changes_nothing() {
        let dal = unique_dal().await;
        let run = running_execution(&dal).await;
        let finished = task(&dal, run, "t::p::w::a", "Completed").await;
        dal.workflow_execution().mark_completed(run).await.unwrap();

        let outcome = dal.workflow_execution().cancel_run(run).await.unwrap();
        let outcome = outcome.expect("the run is there");
        assert!(!outcome.cancelled);
        assert_eq!(outcome.previous_status, "Completed");
        assert_eq!(outcome.tasks_cancelled, 0);
        assert_eq!(status_of_run(&dal, run).await, "Completed");
        assert_eq!(status_of_task(&dal, finished).await, "Completed");

        // A second cancel of a cancelled run changes nothing.
        let other = running_execution(&dal).await;
        assert!(
            dal.workflow_execution()
                .cancel_run(other)
                .await
                .unwrap()
                .unwrap()
                .cancelled
        );
        let again = dal
            .workflow_execution()
            .cancel_run(other)
            .await
            .unwrap()
            .unwrap();
        assert!(!again.cancelled);
        assert_eq!(again.previous_status, "Cancelled");

        assert_eq!(
            dal.workflow_execution()
                .cancel_run(UniversalUuid::new_v4())
                .await
                .unwrap(),
            None
        );
    }

    /// Decisions 2 and 3 of note n-2: a result, a failure, a retry or a
    /// start after the cancel changes nothing on a cancelled task.
    #[tokio::test]
    async fn the_writes_after_a_cancel_change_nothing() {
        let dal = unique_dal().await;
        let run = running_execution(&dal).await;
        let running = task(&dal, run, "t::p::w::running", "Ready").await;
        let waiting = task(&dal, run, "t::p::w::waiting", "NotStarted").await;
        let runner = UniversalUuid::new_v4();
        dal.task_execution()
            .claim_for_runner(running, runner)
            .await
            .unwrap();
        dal.task_execution().mark_started(running).await.unwrap();

        dal.workflow_execution().cancel(run).await.unwrap();

        let tasks = dal.task_execution();
        assert!(!tasks.mark_completed(running, Some(runner)).await.unwrap());
        assert!(!tasks.mark_completed(running, None).await.unwrap());
        assert!(!tasks.mark_failed(running, "late", None).await.unwrap());
        tasks
            .schedule_retry(running, UniversalTimestamp::now(), 2, Some("late failure"))
            .await
            .unwrap();
        tasks.mark_ready(waiting).await.unwrap();
        tasks.mark_started(waiting).await.unwrap();
        tasks.mark_skipped(waiting, "late").await.unwrap();
        assert_eq!(
            tasks.claim_for_runner(waiting, runner).await.unwrap(),
            crate::dal::unified::task_execution::RunnerClaimResult::AlreadyClaimed
        );

        for t in [running, waiting] {
            let row = tasks.get_by_id(t).await.unwrap();
            assert_eq!(row.status, "Cancelled", "{}", row.task_name);
            assert_eq!(row.attempt, 1);
            assert_eq!(row.claimed_by, None);
        }
        assert_eq!(status_of_run(&dal, run).await, "Cancelled");
    }
}

#[cfg(test)]
mod id_prefix_tests {
    use super::*;

    #[test]
    fn a_prefix_is_the_range_of_the_ids_that_start_with_it() {
        let p = IdPrefix::parse("0A1b-2").unwrap();
        assert_eq!(
            p.first().0.to_string(),
            "0a1b2000-0000-0000-0000-000000000000"
        );
        assert_eq!(
            p.last().0.to_string(),
            "0a1b2fff-ffff-ffff-ffff-ffffffffffff"
        );
        let id = "0a1b2c3d-4e5f-6789-abcd-ef0123456789";
        let whole = IdPrefix::parse(id).unwrap();
        assert_eq!(whole.first().0.to_string(), id);
        assert_eq!(whole.last().0.to_string(), id);
    }

    #[test]
    fn a_prefix_that_is_not_hex_or_too_long_is_refused() {
        for bad in ["", "-", "xyz", "0a1b 2", &"a".repeat(33)] {
            assert!(IdPrefix::parse(bad).is_err(), "{bad:?}");
        }
    }

    fn row(
        execution: u128,
        name: &str,
        status: &str,
        at_hour: Option<u32>,
        reason: Option<&str>,
    ) -> ListedTaskRow {
        let at = at_hour.map(|h| {
            UniversalTimestamp(
                chrono::DateTime::parse_from_rfc3339(&format!("2026-01-01T{h:02}:00:00Z"))
                    .unwrap()
                    .with_timezone(&chrono::Utc),
            )
        });
        (
            UniversalUuid(uuid::Uuid::from_u128(execution)),
            UniversalUuid::new_v4(),
            name.to_string(),
            status.to_string(),
            (status == "Failed").then(|| format!("{name} broke")),
            if status == "Failed" { at } else { None },
            reason.map(str::to_string),
            reason.map(|r| format!("{name}: {r}")),
            if reason.is_some() { at } else { None },
        )
    }

    #[test]
    fn the_failed_task_ended_first_and_the_waiting_task_waited_longest() {
        let tasks = listed_tasks(vec![
            row(1, "load", "Failed", Some(5), None),
            row(1, "extract", "Failed", Some(3), None),
            row(1, "report", "Ready", Some(4), Some("no_agent")),
            row(1, "notify", "Ready", Some(2), Some("no_capacity")),
            row(2, "b", "Failed", Some(1), None),
            row(2, "a", "Failed", Some(1), None),
        ]);
        let (failed, waiting) = &tasks[&UniversalUuid(uuid::Uuid::from_u128(1))];
        let failed = failed.as_ref().unwrap();
        assert_eq!(failed.task_name, "extract");
        assert_eq!(failed.last_error.as_deref(), Some("extract broke"));
        let waiting = waiting.as_ref().unwrap();
        assert_eq!(waiting.task_name, "notify");
        assert_eq!(waiting.wait_reason, "no_capacity");
        assert_eq!(waiting.wait_message.as_deref(), Some("notify: no_capacity"));
        assert_eq!(waiting.waiting_tasks, 2);
        // A tie goes to the task name.
        let (failed, waiting) = &tasks[&UniversalUuid(uuid::Uuid::from_u128(2))];
        assert_eq!(failed.as_ref().unwrap().task_name, "a");
        assert!(waiting.is_none());
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod list_tests {
    use super::*;
    use crate::database::Database;
    use crate::models::task_execution::NewTaskExecution;
    use cloacina_api_types::TaskWaitReason;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The database whose queries the instrumentation counts.
    static COUNTED_URL: Mutex<Option<String>> = Mutex::new(None);
    static QUERIES: AtomicUsize = AtomicUsize::new(0);

    /// Counts each query of a connection to [`COUNTED_URL`].
    fn counting() -> Option<Box<dyn diesel::connection::Instrumentation>> {
        let mut counted = false;
        Some(Box::new(
            move |event: diesel::connection::InstrumentationEvent<'_>| match event {
                diesel::connection::InstrumentationEvent::StartEstablishConnection {
                    url, ..
                } => {
                    counted = COUNTED_URL.lock().unwrap().as_deref() == Some(url);
                }
                diesel::connection::InstrumentationEvent::StartQuery { .. } if counted => {
                    QUERIES.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            },
        ))
    }

    async fn dal_at(url: &str) -> DAL {
        let db = Database::new(url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    /// A failed execution with a failed task and a waiting one.
    async fn failed_with_tasks(dal: &DAL, workflow: &str) -> UniversalUuid {
        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: workflow.into(),
                workflow_version: "1.0".into(),
                status: "Failed".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        for name in ["load", "report"] {
            let task = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run,
                    task_name: name.into(),
                    status: "Ready".into(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap()
                .id;
            if name == "load" {
                dal.task_execution()
                    .mark_failed(task, "connection refused", None)
                    .await
                    .unwrap();
            } else {
                let later = UniversalTimestamp(chrono::Utc::now() + chrono::Duration::hours(1));
                let reason = TaskWaitReason::new(TaskWaitReason::NO_AGENT, "no live agent");
                dal.task_execution()
                    .defer_dispatch_because(task, later, Some(&reason))
                    .await
                    .unwrap();
            }
        }
        run
    }

    fn page(limit: i64) -> ExecutionListFilter {
        ExecutionListFilter {
            limit,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn the_list_makes_the_same_queries_for_a_page_of_2_and_of_20() {
        let (_dir, url) = crate::database::test_database_file();
        diesel::connection::set_default_instrumentation(counting).unwrap();
        *COUNTED_URL.lock().unwrap() = Some(url.clone());
        let dal = dal_at(&url).await;
        for _ in 0..20 {
            failed_with_tasks(&dal, "counted").await;
        }

        let count = |limit| {
            let dal = dal.clone();
            async move {
                let before = QUERIES.load(Ordering::SeqCst);
                let listed = dal.workflow_execution().list_filtered(page(limit)).await;
                let listed = listed.unwrap();
                assert_eq!(listed.executions.len(), limit as usize);
                assert!(listed.executions.iter().all(|e| e.failed_task.is_some()));
                QUERIES.load(Ordering::SeqCst) - before
            }
        };
        count(1).await;
        let small = count(2).await;
        let large = count(20).await;
        *COUNTED_URL.lock().unwrap() = None;
        assert!(small > 0, "the instrumentation counted no query");
        assert_eq!(small, large, "a larger page made more queries");
    }

    #[tokio::test]
    async fn a_row_has_its_failed_task_and_its_waiting_task() {
        let dal = DAL::new(crate::database::test_database().await);
        let run = failed_with_tasks(&dal, "fields").await;
        let listed = dal
            .workflow_execution()
            .list_filtered(page(10))
            .await
            .unwrap();
        assert_eq!(listed.total, 1);
        let row = &listed.executions[0];
        assert_eq!(row.execution.id, run);
        let failed = row.failed_task.as_ref().unwrap();
        assert_eq!(failed.task_name, "load");
        assert_eq!(failed.last_error.as_deref(), Some("connection refused"));
        let waiting = row.waiting_task.as_ref().unwrap();
        assert_eq!(waiting.task_name, "report");
        assert_eq!(waiting.wait_reason, "no_agent");
        assert_eq!(waiting.wait_message.as_deref(), Some("no live agent"));
        assert_eq!(waiting.waiting_tasks, 1);
    }
}
