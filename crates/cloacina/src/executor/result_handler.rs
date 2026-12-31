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

//! Shared result handler, for the work after a task runs (COLLIERY-I-0113 / task CLOACINA-T-0630).
//!
//! This code came from the block after the task closure in [`super::ThreadTaskExecutor`].
//! With it, the `FleetExecutor` (CLOACINA-T-0633) reconciles the results that agents report
//! through the **same** order of state writes as the thread executor.
//! Without this shared code, the two executors would drift apart on status
//! transitions, retry decisions, context storage and metric counts.
//! Then the answer to "did this task get the right state?" would depend on *where* it ran.
//!
//! The handler does not depend on *where* the task closure ran.
//! It takes a `Result<Context, ExecutorError>` (the outcome), the identity,
//! the retry policy and the elapsed time. Then it applies all the effects on the stored state.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use tracing::{debug, error, info, warn};

/// COLLIERY-I-0139: is this a TRANSIENT database contention error, so that a retry can help?
/// With concurrent writers, SQLite gives `database is locked` (SQLITE_BUSY,
/// after `busy_timeout` elapses) or `database table is locked` (SQLITE_LOCKED).
/// Postgres has its own transient forms (serialization, deadlock).
///
/// On these errors, a terminal task-state transition must not get lost.
/// A lost `mark_failed` left the task Running FOREVER. This was the HANG
/// of the scenario tests that we reproduced. The workflow future never resolved.
/// The Python `execute()` blocked on its oneshot, and pytest-timeout stayed silent.
pub(crate) fn is_transient_db_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("database is locked")
        || m.contains("database table is locked")
        || m.contains("deadlock detected")
        || m.contains("could not serialize access")
}

/// Retries an async DB write on transient contention errors: `attempts` tries,
/// linear backoff (`base_delay * attempt`). An error that is not transient returns
/// immediately. After the last try, the function returns the last error.
pub(crate) async fn retry_transient<T, E, F, Fut>(
    attempts: u32,
    base_delay: Duration,
    mut op: F,
) -> Result<T, E>
where
    E: std::fmt::Display,
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
{
    let mut last: Option<E> = None;
    for attempt in 1..=attempts {
        match op().await {
            Ok(v) => return Ok(v),
            Err(e) if is_transient_db_error(&e.to_string()) && attempt < attempts => {
                warn!(
                    attempt,
                    attempts,
                    error = %e,
                    "transient DB contention on task-state write — retrying"
                );
                tokio::time::sleep(base_delay * attempt).await;
                last = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.expect("retry_transient: attempts >= 1"))
}

/// The longest time for new tries of a state write while the database gives
/// no connection (CLOACINA-T-1766). One wait for a pool connection takes up to
/// 30 seconds, so a full pool gets two tries.
const CONNECTION_RETRY_WINDOW: Duration = Duration::from_secs(60);

/// Tells if the pool gave no connection. Then no statement ran. A closed pool
/// does not count: the runner stops, and a new try cannot succeed.
fn is_no_connection_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("timeout occurred while") || m.contains("error occurred while creating a new object")
}

/// Tells if the connection broke during a statement. The write can have
/// happened, so only a write that is safe to do again can use this test.
fn is_lost_connection_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("server closed the connection")
        || m.contains("terminating connection")
        || m.contains("no connection to the server")
        || m.contains("connection has been closed unexpectedly")
        || m.contains("could not receive data from server")
        || m.contains("could not send data to server")
}

/// Does the write of a task state again while the database is busy, as
/// [`retry_transient`] does. It also does so while the database gives no
/// connection, for at most [`CONNECTION_RETRY_WINDOW`] (CLOACINA-T-1766).
///
/// `repeatable`: the write can run two times with the effect of one. Then a
/// lost connection also gives a new try.
pub(crate) async fn retry_state_write<T, E, F, Fut>(repeatable: bool, mut op: F) -> Result<T, E>
where
    E: std::fmt::Display,
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
{
    let start = tokio::time::Instant::now();
    let mut tries = 0;
    loop {
        let error = match retry_transient(5, Duration::from_millis(100), &mut op).await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let text = error.to_string();
        let no_connection =
            is_no_connection_error(&text) || (repeatable && is_lost_connection_error(&text));
        if !no_connection || start.elapsed() >= CONNECTION_RETRY_WINDOW {
            return Err(error);
        }
        tries += 1;
        warn!(
            tries,
            error = %error,
            "no database connection for a task-state write; trying again"
        );
        tokio::time::sleep(Duration::from_millis(100) * tries.min(20)).await;
    }
}

use crate::context::Context;
use crate::dal::DAL;
use crate::database::universal_types::UniversalUuid;
use crate::dispatcher::{ExecutionResult, TaskReadyEvent};
use crate::error::{ContextError, ExecutorError, ValidationError};
use crate::executor::context_merge::{TaskChanges, TaskInput};
use crate::executor::context_size::{ContextKind, ContextSizeLimits, check_context_size};
use crate::executor::types::ClaimedTask;
#[cfg(test)]
use crate::retry::RetryCondition;
use crate::retry::RetryHint;
use crate::retry::RetryPolicy;
use cloacina_workflow::TASK_ATTEMPT_KEY;

/// Tells if `err` comes from the database or its pool. The storage layer gives
/// such an error as itself, or in a validation or context error (CLOACINA-T-1766).
fn is_database_error(err: &ExecutorError) -> bool {
    let of_context = |e: &ContextError| {
        matches!(
            e,
            ContextError::Database(_) | ContextError::ConnectionPool(_)
        )
    };
    match err {
        ExecutorError::Database(_) | ExecutorError::ConnectionPool(_) => true,
        ExecutorError::Context(e) => of_context(e),
        ExecutorError::Validation(e) => match e {
            ValidationError::Database(_) | ValidationError::ConnectionPool(_) => true,
            ValidationError::Context(e) => of_context(e),
            _ => false,
        },
        _ => false,
    }
}

/// Bounded `reason` value of `cloacina_tasks_total` for a failed task or a task that retries.
///
/// The set of values has a fixed size: this function fixes the values that it returns,
/// so the label cannot grow with error text.
pub(crate) fn failure_reason(err: &ExecutorError) -> &'static str {
    match err {
        ExecutorError::TaskTimeout => "timeout",
        ExecutorError::TaskExecution(_) => "task_error",
        ExecutorError::Validation(_) if is_database_error(err) => "infrastructure",
        ExecutorError::Validation(_) => "validation_failed",
        ExecutorError::ClaimLost => "claim_lost",
        ExecutorError::Database(_)
        | ExecutorError::ConnectionPool(_)
        | ExecutorError::Context(_) => "infrastructure",
        // COR-11: ContextLoadFailed now reports as its own bounded
        // reason value so operators can distinguish "task failed
        // because we couldn't load its dependency context" from
        // generic infrastructure issues.
        ExecutorError::ContextLoadFailed(_) => "context_load_failed",
        // CLOACINA-T-1047: a context over the hard size limit.
        ExecutorError::ContextTooLarge { .. } => "context_too_large",
        ExecutorError::TaskNotFound(_) | ExecutorError::WorkflowExecutionNotFound(_) => {
            "task_not_found"
        }
        ExecutorError::Serialization(_)
        | ExecutorError::InvalidScope(_)
        | ExecutorError::Semaphore(_) => "unknown",
    }
}

/// Value of the `workflow` label for a task: the workflow part of its
/// `tenant::package::workflow::task` name, or `unknown` when the name does
/// not parse. Capped per tenant by [`crate::metric_labels::workflow_label`].
fn workflow_label(tenant: &str, task_name: &str) -> String {
    match crate::parse_namespace(task_name) {
        Ok(ns) => crate::metric_labels::workflow_label(tenant, &ns.workflow_id),
        Err(_) => "unknown".to_string(),
    }
}

/// Counts one finished task attempt in `cloacina_tasks_total`
/// (CLOACINA-T-1024).
///
/// `status` is `completed`, `failed` or `retried`. `reason` is `ok` or a
/// value of [`failure_reason`]. The method [`TaskResultHandler::handle_outcome`] calls
/// this once per call, so the in-process executor and the fleet executor
/// count in the same way. The in-process executor also calls it for the early
/// exits that fail a task before the handler runs.
pub(crate) fn record_task_outcome(
    dal: &DAL,
    task_name: &str,
    status: &'static str,
    reason: &'static str,
) {
    let tenant = dal.tenant_label();
    metrics::counter!(
        "cloacina_tasks_total",
        "status" => status,
        "reason" => reason,
        "workflow" => workflow_label(tenant, task_name),
        "tenant" => tenant.to_string(),
    )
    .increment(1);
}

/// Handler for the work after a task runs. It applies all the state writes, retry
/// decisions and metric counts for one task. It is `Clone`, so that each executor can
/// hold one and pass copies into the work that it spawns.
#[derive(Clone)]
pub struct TaskResultHandler {
    dal: DAL,
    total_executed: Arc<AtomicU64>,
    total_failed: Arc<AtomicU64>,
    /// `runner_id` for state transitions that the claim guards. `None` when claiming
    /// is off, or for backends that do not use the claim model of one runner per task.
    /// The fleet executor sets its own instance ID here with [`Self::with_runner_id`],
    /// so that `mark_completed` and the other terminal writes stay guarded by the claim.
    runner_id: Option<UniversalUuid>,
    /// CLOACINA-T-1047: the warning and the hard limit on the size of the
    /// context that a task returns.
    context_limits: ContextSizeLimits,
    /// CLOACINA-T-1474: the durations of the attempts this handler recorded.
    /// Clones share them.
    durations: Arc<DurationTotals>,
}

/// The sum and the count of the recorded attempt durations.
#[derive(Default)]
struct DurationTotals {
    sum_ms: AtomicU64,
    count: AtomicU64,
}

impl TaskResultHandler {
    /// Makes a handler that writes task results through `dal`.
    /// It counts the results in `total_executed` and `total_failed`, and guards the writes with
    /// `runner_id`.
    pub fn new(
        dal: DAL,
        total_executed: Arc<AtomicU64>,
        total_failed: Arc<AtomicU64>,
        runner_id: Option<UniversalUuid>,
    ) -> Self {
        Self {
            dal,
            total_executed,
            total_failed,
            runner_id,
            context_limits: ContextSizeLimits::default(),
            durations: Arc::default(),
        }
    }

    /// The mean duration in milliseconds of the attempts that this handler
    /// recorded since its start, or 0 before the first one. It reads the
    /// same durations as `cloacina_task_duration_seconds` (CLOACINA-T-1474).
    pub fn avg_duration_ms(&self) -> u64 {
        let count = self.durations.count.load(Ordering::SeqCst);
        if count == 0 {
            return 0;
        }
        self.durations.sum_ms.load(Ordering::SeqCst) / count
    }

    /// The count of the attempts that this handler marked completed or set
    /// for a retry. The counter is the one that the executor gave to
    /// [`TaskResultHandler::new`].
    pub fn total_executed(&self) -> u64 {
        self.total_executed.load(Ordering::SeqCst)
    }

    /// The count of the attempts that this handler marked failed. The counter
    /// is the one that the executor gave to [`TaskResultHandler::new`].
    pub fn total_failed(&self) -> u64 {
        self.total_failed.load(Ordering::SeqCst)
    }

    /// The same handler with these limits on the size of a result context
    /// (CLOACINA-T-1047). A new handler has the default limits.
    pub fn with_context_limits(mut self, context_limits: ContextSizeLimits) -> Self {
        self.context_limits = context_limits;
        self
    }

    /// The limits on the size of a result context.
    pub fn context_limits(&self) -> ContextSizeLimits {
        self.context_limits
    }

    /// The same handler, but with a guard on its terminal writes (`mark_completed`,
    /// `mark_failed`). They apply only while the runner `runner_id` holds the claim
    /// on the task (CLOACINA-T-1013).
    pub fn with_runner_id(mut self, runner_id: UniversalUuid) -> Self {
        self.runner_id = Some(runner_id);
        self
    }

    /// Applies the state machine for one task after it runs, and returns the
    /// outcome in the form that the dispatcher uses.
    ///
    /// - `event` is the original [`TaskReadyEvent`] (for the IDs in logs and metrics).
    /// - `claimed_task` is the identity that the helpers below use.
    /// - `outcome` is `Ok(produced_context)` on success or `Err(executor_error)`
    ///   on failure.
    /// - The handler reads `retry_policy` only on the error branch.
    /// - `duration` is the wall-clock time of the task closure. The handler uses
    ///   it for logs and puts it into the returned `ExecutionResult`.
    ///
    /// This function saves no record of the changes of the task: a later merge
    /// does not see who changed a value. An executor calls
    /// [`handle_outcome_of`](Self::handle_outcome_of).
    pub async fn handle_outcome(
        &self,
        event: &TaskReadyEvent,
        claimed_task: &ClaimedTask,
        outcome: Result<Context<serde_json::Value>, ExecutorError>,
        retry_policy: &RetryPolicy,
        duration: Duration,
    ) -> ExecutionResult {
        self.handle_outcome_of(None, event, claimed_task, outcome, retry_policy, duration)
            .await
    }

    /// [`handle_outcome`](Self::handle_outcome) for a task that got `input`.
    /// A completed task then also saves which keys it changed, so that the
    /// merge for a later task knows it (CLOACINA-T-1723).
    // Cognitive complexity 58 (limit 25), 16 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub async fn handle_outcome_of(
        &self,
        input: Option<TaskInput>,
        event: &TaskReadyEvent,
        claimed_task: &ClaimedTask,
        outcome: Result<Context<serde_json::Value>, ExecutorError>,
        retry_policy: &RetryPolicy,
        duration: Duration,
    ) -> ExecutionResult {
        // One histogram for the in-process and the fleet path
        // (CLOACINA-T-1024). `duration` is what the executor measured from
        // the start of its dispatch to the result: for a fleet task that
        // includes the hand-off to the agent and the wait for its report.
        metrics::histogram!("cloacina_task_duration_seconds").record(duration.as_secs_f64());
        let duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        self.durations
            .sum_ms
            .fetch_add(duration_ms, Ordering::SeqCst);
        self.durations.count.fetch_add(1, Ordering::SeqCst);

        // CLOACINA-T-1047: measure the context the task returned, here, so
        // the in-process and the fleet path are measured and limited the same
        // way. Over the hard limit the result becomes a failure: the context
        // is not saved, and the retry decision below refuses a retry.
        let mut context_size_bytes: Option<u64> = None;
        // CLOACINA-T-1174: the attempt number is for this attempt only. It is
        // removed before the context is measured and saved, so no later task
        // and no run output sees it.
        let outcome = outcome.map(|mut result_context| {
            result_context.remove(TASK_ATTEMPT_KEY);
            result_context
        });
        let outcome = match outcome {
            Ok(result_context) => match check_context_size(
                &self.context_limits,
                self.dal.tenant_label(),
                &event.task_name,
                ContextKind::Result,
                result_context.data(),
            ) {
                Ok(size_bytes) => {
                    context_size_bytes = Some(size_bytes);
                    Ok(result_context)
                }
                Err(e) => {
                    error!(
                        task_id = %event.task_execution_id,
                        task_name = %event.task_name,
                        error = %e,
                        "Task result context refused; the task fails and is not retried"
                    );
                    Err(e)
                }
            },
            Err(e) => Err(e),
        };

        let (error, error_text) = match outcome {
            Ok(result_context) => {
                // COLLIERY-I-0139: retry transient DB contention — a sqlite-busy
                // context save was failing tasks that SUCCEEDED (the reproduced
                // 'Failed' == 'Completed' assertion flake class).
                // CLOACINA-T-1766: and wait for a connection. The whole save
                // is safe to do again: it changes nothing in a task that has
                // ended.
                let changes = input.map(|input| {
                    input.changes(
                        &super::context_builder::task_id(&claimed_task.task_name),
                        &result_context,
                    )
                });
                match retry_state_write(true, || {
                    self.complete_task(
                        claimed_task,
                        &result_context,
                        context_size_bytes,
                        changes.clone(),
                    )
                })
                .await
                {
                    Ok(()) => {
                        self.total_executed.fetch_add(1, Ordering::SeqCst);
                        record_task_outcome(&self.dal, &event.task_name, "completed", "ok");
                        info!(
                            task_id = %event.task_execution_id,
                            task_name = %event.task_name,
                            duration_ms = duration.as_millis(),
                            "Task executed successfully via dispatcher"
                        );
                        return ExecutionResult::success(event.task_execution_id, duration);
                    }
                    // CLOACINA-T-1766: the attempt failed, so its retry
                    // policy decides, as for each other failure.
                    Err(e) => {
                        let text = format!("Failed to save context: {}", e);
                        (e, text)
                    }
                }
            }
            Err(e) => {
                let text = e.to_string();
                (e, text)
            }
        };

        let reason = failure_reason(&error);
        let should_retry = self
            .should_retry_task(claimed_task, &error, retry_policy)
            .await
            .unwrap_or(false);

        if should_retry {
            // COLLIERY-I-0139: schedule_retry is a terminal state write too —
            // dropping it on sqlite-busy left the task Running forever (the
            // scenario-33 hang the first fix round missed). Retry it, and if
            // it STILL fails, fail the task rather than leave it in limbo.
            // The claim guard makes the write safe to do again: without it, a
            // second write could take back a retry that has already started.
            let retry_delay = Self::retry_delay(retry_policy, claimed_task.attempt, &error);
            match retry_state_write(self.runner_id.is_some(), || {
                self.schedule_task_retry(claimed_task, retry_delay, &error_text)
            })
            .await
            {
                Ok(true) => {
                    self.total_executed.fetch_add(1, Ordering::SeqCst);
                    record_task_outcome(&self.dal, &event.task_name, "retried", reason);
                    ExecutionResult::retry(event.task_execution_id, error_text, duration)
                }
                // CLOACINA-T-1710: the same outcome as an attempt that
                // the heartbeat stopped because of a lost claim.
                Ok(false) => {
                    warn!(
                        task_id = %event.task_execution_id,
                        task_name = %event.task_name,
                        "No retry scheduled: this runner lost the claim, or the task has ended"
                    );
                    self.total_failed.fetch_add(1, Ordering::SeqCst);
                    let reason = failure_reason(&ExecutorError::ClaimLost);
                    record_task_outcome(&self.dal, &event.task_name, "failed", reason);
                    ExecutionResult::failure(event.task_execution_id, error_text, duration)
                }
                Err(sched_err) => {
                    warn!(
                        task_id = %event.task_execution_id,
                        error = %sched_err,
                        "Failed to schedule retry after retries — failing task \
                         instead of leaving it Running"
                    );
                    self.total_failed.fetch_add(1, Ordering::SeqCst);
                    record_task_outcome(&self.dal, &event.task_name, "failed", reason);
                    let error_str =
                        format!("{} (retry scheduling failed: {})", error_text, sched_err);
                    if let Err(mark_err) = retry_state_write(true, || async {
                        self.dal
                            .task_execution()
                            .mark_failed(event.task_execution_id, &error_str, self.runner_id)
                            .await
                    })
                    .await
                    {
                        error!(
                            task_id = %event.task_execution_id,
                            error = %mark_err,
                            "mark_failed FAILED after retries — task row stays Running \
                             until the stale-claim sweeper recovers it; workflow \
                             completion is delayed"
                        );
                    }
                    ExecutionResult::failure(event.task_execution_id, error_str, duration)
                }
            }
        } else {
            self.total_failed.fetch_add(1, Ordering::SeqCst);
            record_task_outcome(&self.dal, &event.task_name, "failed", reason);
            // Mark failed in DB — executor owns all state transitions.
            // COLLIERY-I-0139: retried + never swallowed (see above) — THIS
            // was the primary hang site: the callback scenarios' tasks fail
            // by design, and a sqlite-busy here left them Running forever.
            if let Err(mark_err) = retry_state_write(true, || async {
                self.dal
                    .task_execution()
                    .mark_failed(event.task_execution_id, &error_text, self.runner_id)
                    .await
            })
            .await
            {
                error!(
                    task_id = %event.task_execution_id,
                    error = %mark_err,
                    "mark_failed FAILED after retries — task row stays Running until \
                     the stale-claim sweeper recovers it; workflow completion is delayed"
                );
            }
            ExecutionResult::failure(event.task_execution_id, error_text, duration)
        }
    }

    /// Completes a task: it saves the context, and then links the context and
    /// marks the task completed in one transaction.
    ///
    /// **Order (COR-10):** the context comes first. If its save fails, the task
    /// is still marked Running with our claim, and a later attempt drives it
    /// through this path again. So no task is Completed with no context.
    ///
    /// CLOACINA-T-1723: a runner that lost the claim links nothing, so it does
    /// not replace the context of the runner that has the claim. It leaves a
    /// context row with no link, which a prune can remove.
    async fn complete_task(
        &self,
        claimed_task: &ClaimedTask,
        context: &Context<serde_json::Value>,
        context_size_bytes: Option<u64>,
        changes: Option<TaskChanges>,
    ) -> Result<(), ExecutorError> {
        use crate::models::task_execution_metadata::NewTaskExecutionMetadata;

        let context_id = self.dal.context().create(context).await?;
        let output = NewTaskExecutionMetadata {
            task_execution_id: claimed_task.task_execution_id,
            workflow_execution_id: claimed_task.workflow_execution_id,
            task_name: claimed_task.task_name.clone(),
            context_id,
            context_size_bytes: context_size_bytes.map(|n| i64::try_from(n).unwrap_or(i64::MAX)),
        };
        let applied = self
            .dal
            .task_execution()
            .complete_with_output(
                output,
                changes.map(|changes| changes.of_context(context_id)),
                self.runner_id,
            )
            .await?;

        if !applied {
            warn!(
                task_id = %claimed_task.task_execution_id,
                task_name = %claimed_task.task_name,
                "The task has ended, or another runner now owns it. Its result is not saved: the context row has no link (harmless)"
            );
            return Ok(());
        }

        info!(
            task_id = %claimed_task.task_execution_id,
            task_name = %claimed_task.task_name,
            workflow_id = %claimed_task.workflow_execution_id,
            context_id = ?context_id,
            keys = ?context.data().keys().collect::<Vec<_>>(),
            "Task state change: -> Completed"
        );

        Ok(())
    }

    /// Decides if a failed task can retry. It checks the max attempts, the
    /// `RetryPolicy` conditions and the class of the error.
    async fn should_retry_task(
        &self,
        claimed_task: &ClaimedTask,
        error: &ExecutorError,
        retry_policy: &RetryPolicy,
    ) -> Result<bool, ExecutorError> {
        // Claim loss means another runner owns the task now; retrying from
        // this runner would either fight for the claim or spawn a duplicate
        // attempt. Let the owning runner drive the outcome.
        if matches!(error, ExecutorError::ClaimLost) {
            return Ok(false);
        }

        // CLOACINA-T-1047: a context over the size limit is never retried.
        // The next attempt would build the same context.
        if matches!(error, ExecutorError::ContextTooLarge { .. }) {
            return Ok(false);
        }

        if claimed_task.attempt >= retry_policy.max_attempts {
            debug!(
                "Task {} exceeded max retry attempts ({}/{})",
                claimed_task.task_name, claimed_task.attempt, retry_policy.max_attempts
            );
            return Ok(false);
        }

        let should_retry = Self::retry_allowed(retry_policy, claimed_task.attempt, error);

        debug!(
            "Retry decision for task {}: {} (conditions: {:?}, error: {})",
            claimed_task.task_name, should_retry, retry_policy.retry_conditions, error
        );

        Ok(should_retry)
    }

    /// The retry decision for one failed attempt, with no I/O: `true` when the
    /// policy allows another attempt after `attempt` failed with `error`.
    ///
    /// It is public for the tests of the fleet executor (CLOACINA-T-1014). They show that
    /// the error that it builds from the report of an agent reaches the retry conditions.
    /// A condition is a test on the error text, so the text is part of the
    /// contract.
    pub fn retry_allowed(retry_policy: &RetryPolicy, attempt: i32, error: &ExecutorError) -> bool {
        if matches!(error, ExecutorError::ClaimLost) {
            return false;
        }
        // CLOACINA-T-1047: not retryable under any policy, `AllErrors` and a
        // matching `ErrorPattern` included.
        if matches!(error, ExecutorError::ContextTooLarge { .. }) {
            return false;
        }
        // CLOACINA-T-1354: the task said not to retry it (a provider member's
        // `RetryHint::Never`, for example an HTTP 429).
        if task_retry_hint(error) == Some(RetryHint::Never) {
            return false;
        }
        if attempt >= retry_policy.max_attempts {
            return false;
        }
        // CLOACINA-T-1220: the rule of the policy, `RetryPolicy::conditions_allow`
        // (a retry when any condition allows it). The message only: the
        // details of a failure (a Python traceback) are not part of the
        // contract (CLOACINA-T-1024).
        let error_text = error.to_string();
        let error_msg = crate::task_logs::error_message(&error_text);
        retry_policy.conditions_allow(Self::error_is_transient(error), error_msg)
    }

    /// Decides whether an error looks transient enough to retry under
    /// `RetryCondition::TransientOnly`. The classification reads only the
    /// error.
    pub fn error_is_transient(error: &ExecutorError) -> bool {
        match error {
            ExecutorError::TaskTimeout => true,
            _ if is_database_error(error) => true,
            ExecutorError::TaskNotFound(_) => false,
            ExecutorError::TaskExecution(task_error) => {
                // The message only, not the details of the failure
                // (CLOACINA-T-1024): a traceback names files and modules,
                // and "connection" in a path is not a transient error.
                // The word list of the policy (CLOACINA-T-1220).
                let error_text = task_error.to_string();
                cloacina_workflow::retry::message_is_transient(crate::task_logs::error_message(
                    &error_text,
                ))
            }
            _ => false,
        }
    }

    /// The wait before the retry of `attempt`, which failed with `error`.
    /// It is the delay of the backoff strategy of the retry policy. When the
    /// `RetryHint::After` of the task has a longer wait, it is that wait (CLOACINA-T-1354).
    pub fn retry_delay(
        retry_policy: &RetryPolicy,
        attempt: i32,
        error: &ExecutorError,
    ) -> Duration {
        let policy_delay = retry_policy.calculate_delay(attempt);
        match task_retry_hint(error) {
            Some(hint) => hint.delay(policy_delay),
            None => policy_delay,
        }
    }

    /// Schedules a retry of a task through the DAL, `retry_delay` from now (see
    /// [`Self::retry_delay`]). `error_text` is the failure of the attempt
    /// that ends here. The DAL keeps it with that attempt (CLOACINA-T-1100).
    /// Returns `false` when this runner lost the claim, or the task has ended.
    async fn schedule_task_retry(
        &self,
        claimed_task: &ClaimedTask,
        retry_delay: Duration,
        error_text: &str,
    ) -> Result<bool, ExecutorError> {
        let retry_at = Utc::now() + retry_delay;

        let scheduled = self
            .dal
            .task_execution()
            .schedule_retry_by(
                claimed_task.task_execution_id,
                crate::database::UniversalTimestamp(retry_at),
                claimed_task.attempt + 1,
                Some(error_text),
                self.runner_id,
            )
            .await?;

        if scheduled {
            info!(
                "Scheduled retry for task {} in {:?} (attempt {})",
                claimed_task.task_name,
                retry_delay,
                claimed_task.attempt + 1
            );
        }

        Ok(scheduled)
    }
}

/// The retry hint of the error of a task (CLOACINA-T-1354). `None` for an error
/// that does not come from the task itself.
fn task_retry_hint(error: &ExecutorError) -> Option<RetryHint> {
    match error {
        ExecutorError::TaskExecution(task_error) => task_error.retry_hint(),
        _ => None,
    }
}

/// CLOACINA-T-1354: the retry hint of the error of a task. The retry
/// check and the retry delay read it.
#[cfg(test)]
mod retry_hint_tests {
    use super::*;
    use crate::error::TaskError;
    use crate::retry::BackoffStrategy;

    fn failed(hint: Option<RetryHint>) -> ExecutorError {
        ExecutorError::TaskExecution(TaskError::execution_failed(
            "ns::t",
            "POST https://hooks.example.com: rate limited (HTTP 429)",
            hint,
        ))
    }

    /// The default policy of a constructor node: 3 attempts, all errors.
    fn policy() -> RetryPolicy {
        RetryPolicy::builder()
            .max_attempts(3)
            .backoff_strategy(BackoffStrategy::Fixed)
            .initial_delay(Duration::from_secs(2))
            .with_jitter(false)
            .build()
    }

    #[test]
    fn never_refuses_a_retry_the_policy_allows() {
        assert!(TaskResultHandler::retry_allowed(
            &policy(),
            1,
            &failed(None)
        ));
        assert!(!TaskResultHandler::retry_allowed(
            &policy(),
            1,
            &failed(Some(RetryHint::Never))
        ));
    }

    #[test]
    fn after_keeps_the_policy_decision() {
        let after = failed(Some(RetryHint::After { secs: 30 }));
        assert!(TaskResultHandler::retry_allowed(&policy(), 1, &after));
        // Max attempts still come from the policy.
        assert!(!TaskResultHandler::retry_allowed(&policy(), 3, &after));
    }

    #[test]
    fn after_waits_the_longer_of_the_policy_delay_and_its_wait() {
        let delay = |hint| TaskResultHandler::retry_delay(&policy(), 1, &failed(hint));
        assert_eq!(
            delay(Some(RetryHint::After { secs: 30 })),
            Duration::from_secs(30)
        );
        assert_eq!(
            delay(Some(RetryHint::After { secs: 1 })),
            Duration::from_secs(2)
        );
        assert_eq!(delay(None), Duration::from_secs(2));
    }

    #[test]
    fn other_errors_keep_the_policy() {
        let policy = policy();
        for error in [ExecutorError::TaskTimeout, failed(None)] {
            assert!(TaskResultHandler::retry_allowed(&policy, 1, &error));
            assert_eq!(
                TaskResultHandler::retry_delay(&policy, 1, &error),
                Duration::from_secs(2)
            );
        }
        let context_too_large = ExecutorError::ContextTooLarge {
            kind: "result",
            task: "ns::t".to_string(),
            size_bytes: 2,
            limit_bytes: 1,
            largest_keys: String::new(),
        };
        assert!(!TaskResultHandler::retry_allowed(
            &policy,
            1,
            &context_too_large
        ));
    }
}

#[cfg(test)]
mod is_transient_tests {
    //! These tests moved from `thread_task_executor.rs` in CLOACINA-T-0630 (the classification
    //! function now lives on `TaskResultHandler`). The assertions are the
    //! original ones. They call `error_is_transient` directly.

    use super::*;

    #[test]
    fn test_is_transient_timeout() {
        assert!(TaskResultHandler::error_is_transient(
            &ExecutorError::TaskTimeout
        ));
    }

    #[test]
    fn test_is_transient_task_not_found() {
        assert!(!TaskResultHandler::error_is_transient(
            &ExecutorError::TaskNotFound("missing".to_string())
        ));
    }

    #[test]
    fn test_is_transient_connection_pool() {
        assert!(TaskResultHandler::error_is_transient(
            &ExecutorError::ConnectionPool("pool exhausted".to_string())
        ));
    }

    #[test]
    fn test_is_transient_task_execution_with_timeout_msg() {
        let task_err = crate::error::TaskError::ExecutionFailed {
            message: "connection timeout while waiting".to_string(),
            task_id: "test".to_string(),
            timestamp: chrono::Utc::now(),
        };
        assert!(TaskResultHandler::error_is_transient(
            &ExecutorError::TaskExecution(task_err)
        ));
    }

    #[test]
    fn test_is_transient_task_execution_permanent() {
        let task_err = crate::error::TaskError::ExecutionFailed {
            message: "invalid input data".to_string(),
            task_id: "test".to_string(),
            timestamp: chrono::Utc::now(),
        };
        assert!(!TaskResultHandler::error_is_transient(
            &ExecutorError::TaskExecution(task_err)
        ));
    }

    #[test]
    fn test_is_transient_task_execution_network() {
        let task_err = crate::error::TaskError::ExecutionFailed {
            message: "network unreachable".to_string(),
            task_id: "test".to_string(),
            timestamp: chrono::Utc::now(),
        };
        assert!(TaskResultHandler::error_is_transient(
            &ExecutorError::TaskExecution(task_err)
        ));
    }

    #[test]
    fn test_is_transient_task_execution_unavailable() {
        let task_err = crate::error::TaskError::ExecutionFailed {
            message: "service temporarily unavailable".to_string(),
            task_id: "test".to_string(),
            timestamp: chrono::Utc::now(),
        };
        assert!(TaskResultHandler::error_is_transient(
            &ExecutorError::TaskExecution(task_err)
        ));
    }

    /// CLOACINA-T-1024: the retry conditions do not read the details of a failure
    /// (a Python traceback). They still read the message.
    #[test]
    fn retry_conditions_read_the_message_and_not_the_details() {
        let failure = |message: &str, details: &str| {
            ExecutorError::TaskExecution(crate::error::TaskError::ExecutionFailed {
                message: crate::task_logs::with_error_details(message, details),
                task_id: "test".to_string(),
                timestamp: chrono::Utc::now(),
            })
        };
        let traceback = "Traceback (most recent call last):\n  File \"urllib3/connection.py\", \
                         line 1, in connect\nValueError: bad input";
        let in_details_only = failure("ValueError: bad input", traceback);
        let in_message = failure("ConnectionError: connection refused", traceback);

        assert!(!TaskResultHandler::error_is_transient(&in_details_only));
        assert!(TaskResultHandler::error_is_transient(&in_message));

        let policy = RetryPolicy::builder()
            .max_attempts(3)
            .retry_condition(RetryCondition::ErrorPattern {
                patterns: vec!["connection".to_string()],
            })
            .build();
        assert!(!TaskResultHandler::retry_allowed(
            &policy,
            1,
            &in_details_only
        ));
        assert!(TaskResultHandler::retry_allowed(&policy, 1, &in_message));
    }

    /// CLOACINA-T-1220: the runner and `RetryPolicy::should_retry` give the
    /// same answer: one list of transient words, and a retry when any
    /// condition allows it.
    #[test]
    fn the_runner_and_the_policy_agree_on_a_retry() {
        let task_error = |message: &str| crate::error::TaskError::ExecutionFailed {
            message: message.to_string(),
            task_id: "test".to_string(),
            timestamp: chrono::Utc::now(),
        };
        let policy = |conditions: Vec<RetryCondition>| {
            RetryPolicy::builder()
                .max_attempts(3)
                .retry_conditions(conditions)
                .build()
        };
        let cases = [
            (
                policy(vec![
                    RetryCondition::TransientOnly,
                    RetryCondition::ErrorPattern {
                        patterns: vec!["quota".to_string()],
                    },
                ]),
                "rate limit exceeded",
                true,
            ),
            (
                policy(vec![RetryCondition::TransientOnly]),
                "server busy",
                true,
            ),
            (
                policy(vec![
                    RetryCondition::ErrorPattern {
                        patterns: vec!["deadlock".to_string()],
                    },
                    RetryCondition::ErrorPattern {
                        patterns: vec!["lock timeout".to_string()],
                    },
                ]),
                "lock timeout on table",
                true,
            ),
            (
                policy(vec![RetryCondition::TransientOnly]),
                "invalid input",
                false,
            ),
        ];
        for (policy, message, expected) in cases {
            let error = task_error(message);
            assert_eq!(
                policy.should_retry(&error, 1),
                expected,
                "policy, {message:?}"
            );
            assert_eq!(
                TaskResultHandler::retry_allowed(&policy, 1, &ExecutorError::TaskExecution(error)),
                expected,
                "runner, {message:?}"
            );
        }
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod outcome_metrics_tests {
    //! `handle_outcome` is the one place that counts a task attempt and
    //! records its duration (CLOACINA-T-1024). These tests run it on SQLite
    //! in memory under a thread-local metrics recorder.

    use super::*;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use metrics_util::{CompositeKey, MetricKind};

    type Snapshot = Vec<(CompositeKey, DebugValue)>;

    /// Run one `handle_outcome` call for a new task named `task_name` at
    /// `attempt` and return the metrics it emitted.
    fn run_outcome(
        task_name: &str,
        attempt: i32,
        outcome: Result<Context<serde_json::Value>, ExecutorError>,
    ) -> (ExecutionResult, Snapshot) {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let task_name = task_name.to_string();
        let result = metrics::with_local_recorder(&recorder, || {
            rt.block_on(async move {
                let db = crate::database::test_database().await;
                let dal = DAL::new(db);
                let workflow_id = dal
                    .workflow_execution()
                    .create(NewWorkflowExecution {
                        workflow_name: "orders".into(),
                        workflow_version: "1.0".into(),
                        status: "Running".into(),
                        context_id: None,
                    })
                    .await
                    .unwrap()
                    .id;
                let task_id = dal
                    .task_execution()
                    .create(NewTaskExecution {
                        workflow_execution_id: workflow_id,
                        task_name: task_name.clone(),
                        status: "Running".into(),
                        attempt,
                        max_attempts: 3,
                        trigger_rules: r#"{"type":"Always"}"#.into(),
                        task_configuration: "{}".into(),
                    })
                    .await
                    .unwrap()
                    .id;
                let handler = TaskResultHandler::new(
                    dal,
                    Arc::new(AtomicU64::new(0)),
                    Arc::new(AtomicU64::new(0)),
                    None,
                );
                let event = TaskReadyEvent::new(task_id, workflow_id, task_name.clone(), attempt);
                let claimed = ClaimedTask {
                    task_execution_id: task_id,
                    workflow_execution_id: workflow_id,
                    task_name,
                    attempt,
                };
                handler
                    .handle_outcome(
                        &event,
                        &claimed,
                        outcome,
                        &RetryPolicy::default(),
                        Duration::from_millis(250),
                    )
                    .await
            })
        });
        let snapshot = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .map(|(key, _, _, value)| (key, value))
            .collect();
        (result, snapshot)
    }

    /// Each `cloacina_tasks_total` series as (sorted labels, count).
    fn task_counters(snapshot: &Snapshot) -> Vec<(Vec<(String, String)>, u64)> {
        snapshot
            .iter()
            .filter(|(key, _)| {
                key.kind() == MetricKind::Counter && key.key().name() == "cloacina_tasks_total"
            })
            .map(|(key, value)| {
                let mut labels: Vec<(String, String)> = key
                    .key()
                    .labels()
                    .map(|l| (l.key().to_string(), l.value().to_string()))
                    .collect();
                labels.sort();
                let count = match value {
                    DebugValue::Counter(n) => *n,
                    other => panic!("not a counter: {other:?}"),
                };
                (labels, count)
            })
            .collect()
    }

    fn labels(status: &str, reason: &str, workflow: &str) -> Vec<(String, String)> {
        vec![
            ("reason".to_string(), reason.to_string()),
            ("status".to_string(), status.to_string()),
            ("tenant".to_string(), "public".to_string()),
            ("workflow".to_string(), workflow.to_string()),
        ]
    }

    fn task_error() -> ExecutorError {
        ExecutorError::TaskExecution(crate::error::TaskError::ExecutionFailed {
            message: "boom".to_string(),
            task_id: "load".to_string(),
            timestamp: chrono::Utc::now(),
        })
    }

    fn duration_samples(snapshot: &Snapshot) -> Vec<f64> {
        snapshot
            .iter()
            .filter(|(key, _)| {
                key.kind() == MetricKind::Histogram
                    && key.key().name() == "cloacina_task_duration_seconds"
            })
            .flat_map(|(_, value)| match value {
                DebugValue::Histogram(samples) => {
                    samples.iter().map(|s| s.into_inner()).collect::<Vec<_>>()
                }
                other => panic!("not a histogram: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn handle_outcome_counts_a_completed_task_once_with_its_workflow() {
        let (result, snapshot) = run_outcome(
            "public::embedded::orders::load",
            1,
            Ok(Context::<serde_json::Value>::new()),
        );
        assert!(
            matches!(result.status, crate::dispatcher::ExecutionStatus::Completed),
            "status was {:?}",
            result.status
        );
        assert_eq!(
            task_counters(&snapshot),
            vec![(labels("completed", "ok", "orders"), 1)]
        );
        assert_eq!(duration_samples(&snapshot), vec![0.25]);
    }

    #[test]
    fn handle_outcome_counts_a_failed_task_with_a_bounded_reason() {
        // Attempt 3 of 3: no retry is left.
        let (_, snapshot) = run_outcome("public::embedded::orders::load", 3, Err(task_error()));
        assert_eq!(
            task_counters(&snapshot),
            vec![(labels("failed", "task_error", "orders"), 1)]
        );
        assert_eq!(duration_samples(&snapshot), vec![0.25]);
    }

    #[test]
    fn handle_outcome_counts_a_scheduled_retry_as_retried() {
        let (_, snapshot) = run_outcome(
            "public::embedded::orders::load",
            1,
            Err(ExecutorError::TaskTimeout),
        );
        assert_eq!(
            task_counters(&snapshot),
            vec![(labels("retried", "timeout", "orders"), 1)]
        );
    }

    #[test]
    fn handle_outcome_labels_a_task_name_that_does_not_parse_as_unknown() {
        let (_, snapshot) = run_outcome("not_a_namespace", 3, Err(task_error()));
        assert_eq!(
            task_counters(&snapshot),
            vec![(labels("failed", "task_error", "unknown"), 1)]
        );
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod context_size_tests {
    //! `handle_outcome` measures the context that a task returns, and saves the size
    //! with the metadata row of the task. Over the warning limit, it logs a warning.
    //! Over the hard limit, it fails the task with no retry (CLOACINA-T-1047).
    //! These tests run it on SQLite in memory under a thread-local metrics
    //! recorder.

    use super::*;
    use crate::dispatcher::ExecutionStatus;
    use crate::models::task_execution::{NewTaskExecution, TaskExecution};
    use crate::models::workflow_execution::NewWorkflowExecution;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use metrics_util::{CompositeKey, MetricKind};

    type Snapshot = Vec<(CompositeKey, DebugValue)>;
    type Labels = Vec<(String, String)>;

    const TASK: &str = "public::embedded::orders::load";

    /// What one `handle_outcome` call left behind.
    struct Outcome {
        result: ExecutionResult,
        snapshot: Snapshot,
        /// The task row after the call.
        task: TaskExecution,
        /// `context_size_bytes` of the task's metadata row; `None` when the
        /// task has no metadata row.
        saved_size: Option<Option<i64>>,
        /// `context_id` of the task's metadata row, when the row exists.
        saved_context_id: Option<UniversalUuid>,
    }

    /// Run one `handle_outcome` call for a new task at attempt 1 with a retry
    /// policy of 3 attempts on all errors.
    fn run(
        limits: ContextSizeLimits,
        outcome: Result<Context<serde_json::Value>, ExecutorError>,
    ) -> Outcome {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (result, task, saved_size, saved_context_id) =
            metrics::with_local_recorder(&recorder, || {
                rt.block_on(async move {
                    let db = crate::database::test_database().await;
                    let dal = DAL::new(db);
                    let workflow_id = dal
                        .workflow_execution()
                        .create(NewWorkflowExecution {
                            workflow_name: "orders".into(),
                            workflow_version: "1.0".into(),
                            status: "Running".into(),
                            context_id: None,
                        })
                        .await
                        .unwrap()
                        .id;
                    let task_id = dal
                        .task_execution()
                        .create(NewTaskExecution {
                            workflow_execution_id: workflow_id,
                            task_name: TASK.into(),
                            status: "Running".into(),
                            attempt: 1,
                            max_attempts: 3,
                            trigger_rules: r#"{"type":"Always"}"#.into(),
                            task_configuration: "{}".into(),
                        })
                        .await
                        .unwrap()
                        .id;
                    let handler = TaskResultHandler::new(
                        dal.clone(),
                        Arc::new(AtomicU64::new(0)),
                        Arc::new(AtomicU64::new(0)),
                        None,
                    )
                    .with_context_limits(limits);
                    let event = TaskReadyEvent::new(task_id, workflow_id, TASK.to_string(), 1);
                    let claimed = ClaimedTask {
                        task_execution_id: task_id,
                        workflow_execution_id: workflow_id,
                        task_name: TASK.to_string(),
                        attempt: 1,
                    };
                    let retry_policy = RetryPolicy::builder()
                        .max_attempts(3)
                        .retry_condition(RetryCondition::AllErrors)
                        .build();
                    let result = handler
                        .handle_outcome(
                            &event,
                            &claimed,
                            outcome,
                            &retry_policy,
                            Duration::from_millis(10),
                        )
                        .await;
                    let task = dal.task_execution().get_by_id(task_id).await.unwrap();
                    let metadata = dal
                        .task_execution_metadata()
                        .get_by_task_execution(task_id)
                        .await
                        .ok();
                    let sizes = dal
                        .task_execution_metadata()
                        .context_sizes_for_workflow(workflow_id)
                        .await
                        .unwrap();
                    // The lookup the API uses gives the same size as the row.
                    assert_eq!(
                        sizes.get(&task_id).copied(),
                        metadata.as_ref().and_then(|m| m.context_size_bytes)
                    );
                    (
                        result,
                        task,
                        metadata.as_ref().map(|m| m.context_size_bytes),
                        metadata.and_then(|m| m.context_id),
                    )
                })
            });
        let snapshot = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .map(|(key, _, _, value)| (key, value))
            .collect();
        Outcome {
            result,
            snapshot,
            task,
            saved_size,
            saved_context_id,
        }
    }

    fn sorted_labels(key: &CompositeKey) -> Labels {
        let mut labels: Labels = key
            .key()
            .labels()
            .map(|l| (l.key().to_string(), l.value().to_string()))
            .collect();
        labels.sort();
        labels
    }

    /// Each `cloacina_context_size_bytes` series as (sorted labels, samples).
    fn size_samples(snapshot: &Snapshot) -> Vec<(Labels, Vec<f64>)> {
        snapshot
            .iter()
            .filter(|(key, _)| {
                key.kind() == MetricKind::Histogram
                    && key.key().name() == "cloacina_context_size_bytes"
            })
            .map(|(key, value)| match value {
                DebugValue::Histogram(samples) => (
                    sorted_labels(key),
                    samples.iter().map(|s| s.into_inner()).collect(),
                ),
                other => panic!("not a histogram: {other:?}"),
            })
            .collect()
    }

    /// Each series of the counter `name` as (sorted labels, count).
    fn counters(snapshot: &Snapshot, name: &str) -> Vec<(Labels, u64)> {
        snapshot
            .iter()
            .filter(|(key, _)| key.kind() == MetricKind::Counter && key.key().name() == name)
            .map(|(key, value)| match value {
                DebugValue::Counter(n) => (sorted_labels(key), *n),
                other => panic!("not a counter: {other:?}"),
            })
            .collect()
    }

    fn result_labels() -> Labels {
        vec![
            ("kind".to_string(), "result".to_string()),
            ("tenant".to_string(), "public".to_string()),
        ]
    }

    fn tenant_label() -> Labels {
        vec![("tenant".to_string(), "public".to_string())]
    }

    /// A context with a string of `rows_len` characters under `rows` and a
    /// small `meta` key.
    fn context(rows_len: usize) -> Context<serde_json::Value> {
        let mut ctx = Context::<serde_json::Value>::new();
        ctx.insert("rows", serde_json::json!("x".repeat(rows_len)))
            .unwrap();
        ctx.insert("meta", serde_json::json!({"n": 1})).unwrap();
        ctx
    }

    fn size_of(ctx: &Context<serde_json::Value>) -> u64 {
        ctx.to_json().unwrap().len() as u64
    }

    #[test]
    fn a_result_under_the_limits_is_saved_with_its_size_and_measured() {
        let ctx = context(100);
        let size = size_of(&ctx);
        let out = run(ContextSizeLimits::default(), Ok(ctx));

        assert!(
            matches!(out.result.status, ExecutionStatus::Completed),
            "status was {:?}",
            out.result.status
        );
        assert_eq!(out.task.status, "Completed");
        assert_eq!(out.saved_size, Some(Some(size as i64)));
        assert!(out.saved_context_id.is_some(), "the context is saved");
        assert_eq!(
            size_samples(&out.snapshot),
            vec![(result_labels(), vec![size as f64])]
        );
        assert_eq!(
            counters(&out.snapshot, "cloacina_context_size_warnings_total"),
            vec![]
        );
    }

    #[test]
    fn a_result_between_the_limits_is_saved_and_counted_as_a_warning() {
        let ctx = context(2_000);
        let size = size_of(&ctx);
        let limits = ContextSizeLimits {
            warn_bytes: 1_000,
            max_bytes: 10_000,
        };
        let out = run(limits, Ok(ctx));

        assert_eq!(out.task.status, "Completed");
        assert_eq!(out.saved_size, Some(Some(size as i64)));
        assert_eq!(
            counters(&out.snapshot, "cloacina_context_size_warnings_total"),
            vec![(tenant_label(), 1)]
        );
        assert_eq!(
            size_samples(&out.snapshot),
            vec![(result_labels(), vec![size as f64])]
        );
    }

    #[test]
    fn a_result_over_the_hard_limit_fails_once_and_is_not_retried() {
        let ctx = context(20_000);
        let size = size_of(&ctx);
        let limits = ContextSizeLimits {
            warn_bytes: 1_000,
            max_bytes: 10_000,
        };
        // Attempt 1 of a policy with 3 attempts on all errors.
        let out = run(limits, Ok(ctx));

        assert!(
            matches!(out.result.status, ExecutionStatus::Failed),
            "status was {:?}",
            out.result.status
        );
        let expected = format!(
            "Context too large: the result context of task '{TASK}' is {size} bytes, over the \
             limit of 10000 bytes. Largest keys: rows (20002 bytes), meta (7 bytes). Write \
             large data to storage in the task and pass a reference in the context."
        );
        assert_eq!(out.result.error.as_deref(), Some(expected.as_str()));

        // The task row: failed, no retry scheduled, the error on the row.
        assert_eq!(out.task.status, "Failed");
        assert_eq!(out.task.attempt, 1);
        assert!(out.task.retry_at.is_none(), "no retry is scheduled");
        assert_eq!(out.task.last_error.as_deref(), Some(expected.as_str()));

        // The context is not saved.
        assert_eq!(out.saved_size, None, "no metadata row is written");

        // Counted once as failed, never as retried; measured; no warning.
        assert_eq!(
            counters(&out.snapshot, "cloacina_tasks_total"),
            vec![(
                vec![
                    ("reason".to_string(), "context_too_large".to_string()),
                    ("status".to_string(), "failed".to_string()),
                    ("tenant".to_string(), "public".to_string()),
                    ("workflow".to_string(), "orders".to_string()),
                ],
                1
            )]
        );
        assert_eq!(
            size_samples(&out.snapshot),
            vec![(result_labels(), vec![size as f64])]
        );
        assert_eq!(
            counters(&out.snapshot, "cloacina_context_size_warnings_total"),
            vec![]
        );
    }

    #[test]
    fn the_same_policy_retries_an_ordinary_task_error() {
        // The control for the test above: with this policy a task error at
        // attempt 1 is retried.
        let err = ExecutorError::TaskExecution(crate::error::TaskError::ExecutionFailed {
            message: "boom".to_string(),
            task_id: "load".to_string(),
            timestamp: chrono::Utc::now(),
        });
        let out = run(ContextSizeLimits::default(), Err(err));
        assert!(
            matches!(out.result.status, ExecutionStatus::Retry),
            "status was {:?}",
            out.result.status
        );
        assert!(size_samples(&out.snapshot).is_empty());
    }

    #[test]
    fn limits_of_zero_accept_a_large_result() {
        let ctx = context(20_000);
        let size = size_of(&ctx);
        let out = run(ContextSizeLimits::OFF, Ok(ctx));
        assert_eq!(out.task.status, "Completed");
        assert_eq!(out.saved_size, Some(Some(size as i64)));
        assert_eq!(
            counters(&out.snapshot, "cloacina_context_size_warnings_total"),
            vec![]
        );
    }

    #[test]
    fn no_retry_policy_allows_a_retry_of_a_context_too_large_error() {
        let error = ExecutorError::ContextTooLarge {
            kind: "result",
            task: TASK.to_string(),
            size_bytes: 20,
            limit_bytes: 10,
            largest_keys: "rows (18 bytes)".to_string(),
        };
        for condition in [
            RetryCondition::AllErrors,
            RetryCondition::TransientOnly,
            RetryCondition::ErrorPattern {
                patterns: vec!["context too large".to_string()],
            },
        ] {
            let policy = RetryPolicy::builder()
                .max_attempts(3)
                .retry_condition(condition.clone())
                .build();
            assert!(
                !TaskResultHandler::retry_allowed(&policy, 1, &error),
                "retried under {condition:?}"
            );
        }
        assert!(!TaskResultHandler::error_is_transient(&error));
        assert_eq!(failure_reason(&error), "context_too_large");
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod attempt_error_tests {
    //! The DAL keeps the error of each failed attempt, not only the last one
    //! (CLOACINA-T-1100). SQLite in memory.

    use super::*;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;

    const TASK: &str = "public::embedded::orders::load";

    struct Run {
        dal: DAL,
        workflow_id: UniversalUuid,
        task_id: UniversalUuid,
        handler: TaskResultHandler,
    }

    async fn new_run() -> Run {
        let db = crate::database::test_database().await;
        let dal = DAL::new(db);
        let workflow_id = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "orders".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        let task_id = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: workflow_id,
                task_name: TASK.into(),
                status: "Running".into(),
                attempt: 1,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap()
            .id;
        let handler = TaskResultHandler::new(
            dal.clone(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            None,
        );
        Run {
            dal,
            workflow_id,
            task_id,
            handler,
        }
    }

    fn failure(message: &str, details: &str) -> ExecutorError {
        ExecutorError::TaskExecution(crate::error::TaskError::ExecutionFailed {
            message: crate::task_logs::with_error_details(message, details),
            task_id: "load".to_string(),
            timestamp: chrono::Utc::now(),
        })
    }

    /// One attempt of the task, with a policy of 3 attempts on all errors.
    async fn attempt(
        run: &Run,
        attempt: i32,
        outcome: Result<Context<serde_json::Value>, ExecutorError>,
    ) -> ExecutionResult {
        let event = TaskReadyEvent::new(run.task_id, run.workflow_id, TASK.to_string(), attempt);
        let claimed = ClaimedTask {
            task_execution_id: run.task_id,
            workflow_execution_id: run.workflow_id,
            task_name: TASK.to_string(),
            attempt,
        };
        let policy = RetryPolicy::builder()
            .max_attempts(3)
            .retry_condition(RetryCondition::AllErrors)
            .build();
        run.handler
            .handle_outcome(&event, &claimed, outcome, &policy, Duration::from_millis(5))
            .await
    }

    /// Every text the run stores about the task: the task row's error
    /// columns and the data of its execution events.
    async fn stored_texts(run: &Run) -> Vec<String> {
        let task = run
            .dal
            .task_execution()
            .get_by_id(run.task_id)
            .await
            .unwrap();
        let mut texts: Vec<String> = [task.last_error, task.error_details]
            .into_iter()
            .flatten()
            .collect();
        for event in run
            .dal
            .execution_event()
            .list_by_workflow(run.workflow_id)
            .await
            .unwrap()
        {
            texts.extend(event.event_data);
        }
        texts
    }

    /// Attempt 1 fails, attempt 2 succeeds: the DAL stores the error of attempt 1.
    #[tokio::test]
    async fn the_error_of_a_retried_attempt_is_kept() {
        let run = new_run().await;
        let traceback =
            "Traceback (most recent call last):\n  File \"load.py\", line 3\nValueError: first";
        let first = attempt(&run, 1, Err(failure("first failure", traceback))).await;
        assert!(
            matches!(first.status, crate::dispatcher::ExecutionStatus::Retry),
            "status was {:?}",
            first.status
        );
        let second = attempt(&run, 2, Ok(Context::<serde_json::Value>::new())).await;
        assert!(
            matches!(second.status, crate::dispatcher::ExecutionStatus::Completed),
            "status was {:?}",
            second.status
        );

        let texts = stored_texts(&run).await;
        let errors = run
            .dal
            .task_execution()
            .attempt_errors(run.task_id)
            .await
            .unwrap();
        assert!(
            errors.iter().any(|e| e.message.contains("first failure")),
            "no stored error of attempt 1; stored: {texts:?}"
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].attempt, 1);
        // The message as `last_error` holds it: the executor error's text.
        assert!(
            errors[0].message.ends_with(": first failure"),
            "{}",
            errors[0].message
        );
        assert_eq!(errors[0].details.as_deref(), Some(traceback));
        // The task row of the succeeded task holds no error.
        let task = run
            .dal
            .task_execution()
            .get_by_id(run.task_id)
            .await
            .unwrap();
        assert_eq!(task.last_error, None);
    }

    /// Three failed attempts keep three errors, each with its number; the
    /// last is also in `last_error`. Details are cut as `error_details` is.
    #[tokio::test]
    async fn each_failed_attempt_keeps_its_own_error() {
        let run = new_run().await;
        let long = format!(
            "{}END",
            "x".repeat(crate::task_logs::MAX_ERROR_DETAILS_BYTES)
        );
        attempt(&run, 1, Err(failure("one", "trace one"))).await;
        attempt(&run, 2, Err(failure("two", &long))).await;
        let last = attempt(&run, 3, Err(failure("three", ""))).await;
        assert!(
            matches!(last.status, crate::dispatcher::ExecutionStatus::Failed),
            "status was {:?}",
            last.status
        );

        let errors = run
            .dal
            .task_execution()
            .attempt_errors(run.task_id)
            .await
            .unwrap();
        let seen: Vec<(i32, &str)> = errors
            .iter()
            .map(|e| (e.attempt, e.message.rsplit(": ").next().unwrap_or_default()))
            .collect();
        assert_eq!(seen, vec![(1, "one"), (2, "two"), (3, "three")]);
        assert_eq!(errors[0].details.as_deref(), Some("trace one"));
        let cut = errors[1].details.as_deref().unwrap();
        assert!(cut.len() <= crate::task_logs::MAX_ERROR_DETAILS_BYTES + 64);
        assert!(cut.ends_with("END"));
        assert_eq!(errors[2].details, None);

        let task = run
            .dal
            .task_execution()
            .get_by_id(run.task_id)
            .await
            .unwrap();
        assert_eq!(task.last_error.as_deref(), Some(errors[2].message.as_str()));

        let by_task = run
            .dal
            .task_execution()
            .attempt_errors_for_workflow(run.workflow_id)
            .await
            .unwrap();
        assert_eq!(by_task.get(&run.task_id).map(Vec::len), Some(3));
    }

    /// CLOACINA-T-1766: the pool has no free connection for 45 seconds when a
    /// task ends. The handler saves the result after the wait, and the task
    /// does not run again. The time is the paused clock of Tokio.
    #[tokio::test]
    async fn a_save_waits_for_a_database_connection() {
        let run = new_run().await;
        let db = run.dal.database.clone();
        let mut held = Vec::new();
        // The size of a SQLite pool.
        for _ in 0..4 {
            held.push(db.get_sqlite_connection().await.unwrap());
        }
        tokio::time::pause();
        let holder = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(45)).await;
            drop(held);
        });
        let mut context = Context::<serde_json::Value>::new();
        context.insert("rows", serde_json::json!(3)).unwrap();
        let result = attempt(&run, 1, Ok(context)).await;
        tokio::time::resume();
        holder.await.unwrap();

        assert!(
            matches!(result.status, crate::dispatcher::ExecutionStatus::Completed),
            "status was {:?}: {:?}",
            result.status,
            result.error
        );
        let task = run
            .dal
            .task_execution()
            .get_by_id(run.task_id)
            .await
            .unwrap();
        assert_eq!((task.status.as_str(), task.attempt), ("Completed", 1));
        let saved = run
            .dal
            .task_execution_metadata()
            .get_by_task_execution(run.task_id)
            .await
            .unwrap();
        assert!(saved.context_id.is_some(), "the result has no context");
    }

    /// CLOACINA-T-1766: a save that fails for good is a failed attempt. The
    /// retry policy gives the next attempt, and the last one ends the task.
    #[tokio::test]
    async fn a_save_that_fails_for_good_follows_the_retry_policy() {
        use diesel::prelude::*;
        let run = new_run().await;
        let conn = run.dal.database.get_sqlite_connection().await.unwrap();
        conn.interact(|conn| {
            diesel::sql_query(
                "CREATE TRIGGER no_contexts BEFORE INSERT ON contexts \
                 BEGIN SELECT RAISE(ABORT, 'contexts are refused'); END",
            )
            .execute(conn)
            .unwrap();
        })
        .await
        .unwrap();
        drop(conn);

        for number in 1..=3 {
            let mut context = Context::<serde_json::Value>::new();
            context.insert("rows", serde_json::json!(3)).unwrap();
            attempt(&run, number, Ok(context)).await;
            let task = run
                .dal
                .task_execution()
                .get_by_id(run.task_id)
                .await
                .unwrap();
            let expected = if number < 3 {
                ("Ready", number + 1)
            } else {
                ("Failed", 3)
            };
            assert_eq!((task.status.as_str(), task.attempt), expected);
            let error = task.last_error.unwrap_or_default();
            assert!(
                number < 3 || error.contains("Failed to save context"),
                "{error}"
            );
        }
    }

    /// CLOACINA-T-1766: a database error counts as one in each form that the
    /// storage layer gives it. An error of the task data does not.
    #[test]
    fn a_wrapped_database_error_is_transient_and_infrastructure() {
        let pool = || "Timeout occurred while waiting for a slot".to_string();
        let database = || diesel::result::Error::NotFound;
        for error in [
            ExecutorError::Validation(ValidationError::ConnectionPool(pool())),
            ExecutorError::Validation(ValidationError::Database(database())),
            ExecutorError::Validation(ValidationError::Context(ContextError::ConnectionPool(
                pool(),
            ))),
            ExecutorError::Context(ContextError::Database(database())),
        ] {
            assert!(TaskResultHandler::error_is_transient(&error), "{error}");
            assert_eq!(failure_reason(&error), "infrastructure", "{error}");
        }
        let other = ExecutorError::Validation(ValidationError::EmptyWorkflow);
        assert!(!TaskResultHandler::error_is_transient(&other));
        assert_eq!(failure_reason(&other), "validation_failed");
    }
}
