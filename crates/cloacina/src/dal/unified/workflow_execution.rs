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
pub(crate) const TERMINAL_EXECUTION_STATUSES: [&str; 3] = ["Completed", "Failed", "Cancelled"];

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
    /// SQL `LIMIT`. The caller must bound it (the route checks
    /// `limit <= 1000`). The DAL trusts the value that it gets.
    pub limit: i64,
    /// SQL `OFFSET`.
    pub offset: i64,
}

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

/// Data access layer for workflow execution operations with runtime backend selection.
#[derive(Clone)]
pub struct WorkflowExecutionDAL<'a> {
    dal: &'a DAL,
}

impl<'a> WorkflowExecutionDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Creates a new workflow execution record in the database.
    ///
    /// This operation is transactional: one transaction writes the workflow
    /// record and the execution event.
    pub async fn create(
        &self,
        new_execution: NewWorkflowExecution,
    ) -> Result<WorkflowExecutionRecord, ValidationError> {
        use diesel::connection::Connection;

        let execution: UnifiedWorkflowExecution = crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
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

    pub async fn get_by_id(
        &self,
        id: UniversalUuid,
    ) -> Result<WorkflowExecutionRecord, ValidationError> {
        let execution: UnifiedWorkflowExecution = crate::interact_on_backend!(self.dal, |conn| {
            workflow_executions::table.find(id).first(conn)
        })?;

        Ok(execution.into())
    }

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

    pub async fn update_status(
        &self,
        id: UniversalUuid,
        status: &str,
    ) -> Result<(), ValidationError> {
        let status = status.to_string();
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(workflow_executions::table.find(id))
                .set((
                    workflow_executions::status.eq(status),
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
    /// ([`run_alerts`]), the same transaction also writes the notice row.
    pub async fn mark_completed(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        self.mark_completed_with_notice(id, run_alerts::is_enabled(RunOutcome::Completed))
            .await
    }

    async fn mark_completed_with_notice(
        &self,
        id: UniversalUuid,
        notice: bool,
    ) -> Result<(), ValidationError> {
        use diesel::connection::Connection;

        let tenant = self.dal.database.schema().map(str::to_string);
        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Only transition from Running to Completed — prevents duplicate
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
    /// ([`run_alerts`]), the same transaction also writes the notice row.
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
        use diesel::connection::Connection;

        let reason = reason.to_string();
        let tenant = self.dal.database.schema().map(str::to_string);
        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Only transition from Running to Failed — prevents duplicate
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
    ///   ([`run_alerts`]), the notice row.
    ///
    /// A run that has ended changes nothing: the answer has `cancelled:
    /// false` and its status. `None`: no run has the id.
    ///
    /// The answer lists the fleet dispatches that were open, so the caller
    /// can tell each agent to stop.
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
        use crate::database::schema::unified::task_executions;
        use diesel::connection::Connection;

        let now = UniversalTimestamp::now();
        let tenant = self.dal.database.schema().map(str::to_string);
        let outcome = crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<Option<RunCancel>, diesel::result::Error, _>(|conn| {
                let status: Option<String> = workflow_executions::table
                    .find(id)
                    .select(workflow_executions::status)
                    .first(conn)
                    .optional()?;
                let Some(previous_status) = status else {
                    return Ok(None);
                };
                let ended = RunCancel {
                    previous_status: previous_status.clone(),
                    cancelled: false,
                    tasks_cancelled: 0,
                    stopped_dispatches: Vec::new(),
                };
                if !CANCELLABLE_RUN_STATUSES.contains(&previous_status.as_str()) {
                    return Ok(Some(ended));
                }
                let rows =
                    diesel::update(workflow_executions::table.find(id).filter(
                        workflow_executions::status.eq_any(CANCELLABLE_RUN_STATUSES.to_vec()),
                    ))
                    .set((
                        workflow_executions::status.eq("Cancelled"),
                        workflow_executions::completed_at.eq(Some(now)),
                        workflow_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;
                if rows == 0 {
                    return Ok(Some(ended));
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

                let event_data = serde_json::json!({
                    "previous_status": previous_status,
                    "tasks_cancelled": tasks_cancelled,
                })
                .to_string();
                diesel::insert_into(execution_events::table)
                    .values(&NewUnifiedExecutionEvent {
                        id: UniversalUuid::new_v4(),
                        workflow_execution_id: id,
                        task_execution_id: None,
                        event_type: ExecutionEventType::WorkflowCancelled.as_str().to_string(),
                        event_data: Some(event_data),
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
                            tenant,
                            now,
                        ))
                        .execute(conn)?;
                }

                Ok(Some(RunCancel {
                    previous_status,
                    cancelled: true,
                    tasks_cancelled,
                    stopped_dispatches,
                }))
            })
        })?;

        Ok(outcome)
    }

    /// Cancels the runs of a package version that have not ended
    /// (CLOACINA-T-1119). These are the executions with a pin to
    /// `(package_name, version)` (CLOACINA-T-1018). When the caller gives
    /// `workflow_name`, they are also the executions of it with no pin to
    /// any version of the package yet. That is a run whose first task did not
    /// go out yet. Each ends `Cancelled`, with `reason` as its error, in one
    /// transaction. Returns how many runs the call cancelled.
    pub async fn cancel_package_runs(
        &self,
        package_name: &str,
        version: &str,
        workflow_name: Option<&str>,
        reason: &str,
    ) -> Result<usize, ValidationError> {
        use crate::database::schema::unified::workflow_execution_package_pins as pins;
        use diesel::connection::Connection;

        let (name, ver) = (package_name.to_string(), version.to_string());
        let workflow = workflow_name.map(str::to_string);
        let reason = reason.to_string();
        let cancelled = crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<usize, diesel::result::Error, _>(|conn| {
                let mut ids: Vec<UniversalUuid> = pins::table
                    .filter(pins::package_name.eq(&name))
                    .filter(pins::version.eq(&ver))
                    .select(pins::workflow_execution_id)
                    .load(conn)?;
                if let Some(workflow) = &workflow {
                    let pinned_to_package: std::collections::HashSet<UniversalUuid> = pins::table
                        .filter(pins::package_name.eq(&name))
                        .select(pins::workflow_execution_id)
                        .load::<UniversalUuid>(conn)?
                        .into_iter()
                        .collect();
                    let open: Vec<UniversalUuid> = workflow_executions::table
                        .filter(workflow_executions::workflow_name.eq(workflow))
                        .filter(
                            workflow_executions::status
                                .ne_all(TERMINAL_EXECUTION_STATUSES.to_vec()),
                        )
                        .select(workflow_executions::id)
                        .load(conn)?;
                    ids.extend(
                        open.into_iter()
                            .filter(|id| !pinned_to_package.contains(id)),
                    );
                }
                let now = UniversalTimestamp::now();
                let mut cancelled = 0usize;
                // Pins of ended runs stay, so the ids go in chunks to keep
                // under the bind limits.
                for chunk in ids.chunks(500) {
                    cancelled += diesel::update(
                        workflow_executions::table
                            .filter(workflow_executions::id.eq_any(chunk.to_vec()))
                            .filter(
                                workflow_executions::status
                                    .ne_all(TERMINAL_EXECUTION_STATUSES.to_vec()),
                            ),
                    )
                    .set((
                        workflow_executions::status.eq("Cancelled"),
                        workflow_executions::completed_at.eq(Some(now)),
                        workflow_executions::error_details.eq(Some(reason.clone())),
                        workflow_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;
                }
                Ok(cancelled)
            })
        })?;
        Ok(cancelled)
    }

    /// Pauses a running workflow execution.
    ///
    /// Sets the workflow status to 'Paused', records the pause timestamp,
    /// and stores a reason for the pause when the caller gives one.
    ///
    /// This operation is transactional: one transaction writes the status
    /// update and the execution event.
    pub async fn pause(
        &self,
        id: UniversalUuid,
        reason: Option<&str>,
    ) -> Result<(), ValidationError> {
        use diesel::connection::Connection;

        let reason = reason.map(|r| r.to_string());
        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Update workflow status
                diesel::update(workflow_executions::table.find(id))
                    .set((
                        workflow_executions::status.eq("Paused"),
                        workflow_executions::paused_at.eq(Some(now)),
                        workflow_executions::pause_reason.eq(&reason),
                        workflow_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;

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

                Ok(())
            })
        })?;

        Ok(())
    }

    /// Resumes a paused workflow execution.
    ///
    /// Sets the workflow status back to 'Running' and clears the pause metadata.
    ///
    /// This operation is transactional: one transaction writes the status
    /// update and the execution event.
    pub async fn resume(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        use diesel::connection::Connection;

        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let now = UniversalTimestamp::now();

                // Update workflow status
                diesel::update(workflow_executions::table.find(id))
                    .set((
                        workflow_executions::status.eq("Running"),
                        workflow_executions::paused_at.eq(None::<UniversalTimestamp>),
                        workflow_executions::pause_reason.eq(None::<String>),
                        workflow_executions::updated_at.eq(now),
                    ))
                    .execute(conn)?;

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

                Ok(())
            })
        })?;

        Ok(())
    }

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

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn list_recent(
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
    pub async fn list_filtered(
        &self,
        filter: ExecutionListFilter,
    ) -> Result<Vec<WorkflowExecutionRecord>, ValidationError> {
        let executions: Vec<UnifiedWorkflowExecution> =
            crate::interact_on_backend!(self.dal, |conn| {
                let mut query = workflow_executions::table.into_boxed();
                if let Some(ref status) = filter.status {
                    query = query.filter(workflow_executions::status.eq(status.clone()));
                }
                if let Some(ref name) = filter.workflow_name {
                    query = query.filter(workflow_executions::workflow_name.eq(name.clone()));
                }
                query
                    .order(workflow_executions::started_at.desc())
                    .limit(filter.limit)
                    .offset(filter.offset)
                    .load(conn)
            })?;

        Ok(executions.into_iter().map(Into::into).collect())
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod run_alert_notice_tests {
    use super::*;
    use crate::database::Database;
    use crate::run_alerts::{KIND, RECIPIENT, RunFinishedNotice};

    async fn unique_dal() -> DAL {
        let url = format!(
            "file:run_alert_notice_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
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
    use crate::database::Database;
    use crate::models::task_execution::NewTaskExecution;

    async fn unique_dal() -> DAL {
        let url = format!(
            "file:run_cancel_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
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
