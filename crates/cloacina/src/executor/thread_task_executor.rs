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

//! Task Executor Module
//!
//! This module holds the core task execution of the Cloacina workflow system.
//! `ThreadTaskExecutor` implements the `TaskExecutor` trait for execution through the dispatcher.
//!
//! The executor:
//! - runs tasks within their time limits
//! - handles task retries and errors
//! - keeps the execution state of each task
//! - loads task dependencies and manages the context
//!
//! ## Dispatcher Integration
//!
//! ThreadTaskExecutor implements the `TaskExecutor` trait. So you can register it
//! with a dispatcher, which sends task events to it directly. The dispatcher routes
//! each `TaskReadyEvent` to an executor by its routing rules.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::sync::Semaphore;
use tracing::Instrument;

use super::slot_token::SlotToken;
use super::task_handle::{TaskHandle, with_task_handle};
use super::types::{ClaimedTask, ExecutorConfig};
use crate::Runtime;
use crate::dal::DAL;
use crate::database::universal_types::UniversalUuid;
use crate::dispatcher::{
    DispatchError, ExecutionResult, ExecutorMetrics, TaskExecutor, TaskReadyEvent,
};
use crate::error::ExecutorError;
use crate::{Context, Database, Task, TaskRegistry, parse_namespace};
use async_trait::async_trait;

/// ThreadTaskExecutor runs tasks on threads of this process.
///
/// This executor runs tasks in the current process and manages:
/// - task execution within time limits
/// - the context and the dependencies
/// - errors and retries
/// - the stored state
///
/// The executor keeps its own instance ID for logs and claims.
/// It uses its `Runtime` to find the implementation of a task.
///
/// ## Dispatcher Integration
///
/// ThreadTaskExecutor implements the `TaskExecutor` trait. So you can
/// register it with a dispatcher, which sends task events to it directly through the
/// `execute()` method.
pub struct ThreadTaskExecutor {
    /// Database connection pool that stores the task state
    database: Database,
    /// Data Access Layer for database operations
    dal: DAL,
    /// Registry of available task implementations
    task_registry: Arc<TaskRegistry>,
    /// Scoped runtime that finds tasks (for the `execute` path of the dispatcher)
    runtime: Arc<Runtime>,
    /// Unique ID of this executor instance
    instance_id: UniversalUuid,
    /// Configuration parameters of the executor
    config: ExecutorConfig,
    /// Semaphore that controls the slots of concurrent tasks
    semaphore: Arc<Semaphore>,
    /// Metrics: total tasks executed. It is an `Arc`, so that clones and the shared
    /// [`crate::executor::TaskResultHandler`] (CLOACINA-T-0630) see the same counter.
    total_executed: Arc<AtomicU64>,
    /// Metrics: total tasks failed.
    total_failed: Arc<AtomicU64>,
    /// Shared handler for the work after a task runs (CLOACINA-T-0630). It holds the same DAL,
    /// counters and runner_id as this executor. The `FleetExecutor` (CLOACINA-T-0633)
    /// builds a similar handler, so the thread path and the fleet path share
    /// one order of state writes.
    result_handler: crate::executor::TaskResultHandler,
    /// Optional secret resolver (CLOACINA-T-0858). When the caller sets it, the
    /// context of each task carries it, so that a task body can call
    /// `context.secret(...)`. `None` when this runner has no secrets
    /// configuration.
    secret_resolver: Option<Arc<dyn cloacina_workflow::secret::SecretResolver>>,
    /// CLOACINA-T-1081: whether a task reads only the secrets that its package
    /// declares.
    secret_grants: crate::security::SecretGrantMode,
}

impl ThreadTaskExecutor {
    /// COLLIERY-I-0139: a terminal state write must never get lost silently. A
    /// lost `mark_failed` leaves the task row Running forever and stops the
    /// workflow. This function retries on transient DB contention, and logs an error after the last try.
    async fn mark_failed_reliably(
        &self,
        task_execution_id: UniversalUuid,
        error_msg: &str,
        runner_id: Option<UniversalUuid>,
    ) {
        let result = super::result_handler::retry_transient(
            5,
            std::time::Duration::from_millis(100),
            || async {
                self.dal
                    .task_execution()
                    .mark_failed(task_execution_id, error_msg, runner_id)
                    .await
            },
        )
        .await;
        if let Err(e) = result {
            tracing::error!(
                task_id = %task_execution_id,
                error = %e,
                "mark_failed FAILED after retries — task row stays Running until \
                 the stale-claim sweeper recovers it; workflow completion is delayed"
            );
        }
    }

    /// Creates a new ThreadTaskExecutor.
    ///
    /// # Arguments
    /// * `database` - Database connection pool that stores the task state
    /// * `task_registry` - Registry of the available task implementations
    /// * `config` - Configuration parameters of the executor
    ///
    /// # Returns
    /// A new ThreadTaskExecutor with a random instance ID
    pub fn new(
        database: Database,
        task_registry: Arc<TaskRegistry>,
        config: ExecutorConfig,
    ) -> Self {
        Self::with_runtime_and_registry(database, task_registry, Arc::new(Runtime::new()), config)
    }

    /// Creates a new ThreadTaskExecutor with a specific runtime.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_runtime_and_registry(
        database: Database,
        task_registry: Arc<TaskRegistry>,
        runtime: Arc<Runtime>,
        config: ExecutorConfig,
    ) -> Self {
        let dal = DAL::new(database.clone());
        let max_concurrent = config.max_concurrent_tasks;
        let instance_id = UniversalUuid::new_v4();
        let total_executed = Arc::new(AtomicU64::new(0));
        let total_failed = Arc::new(AtomicU64::new(0));
        // `runner_id` for claim-guarded transitions only applies when claiming
        // is enabled; mirror the same logic the inline `claim_runner_id` had.
        let runner_id = if config.enable_claiming {
            Some(instance_id)
        } else {
            None
        };
        let result_handler = crate::executor::TaskResultHandler::new(
            dal.clone(),
            total_executed.clone(),
            total_failed.clone(),
            runner_id,
        )
        .with_context_limits(config.context_limits);

        Self {
            database,
            dal,
            task_registry,
            runtime,
            instance_id,
            config,
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            total_executed,
            total_failed,
            result_handler,
            secret_resolver: None,
            secret_grants: crate::security::SecretGrantMode::Unrestricted,
        }
    }

    /// Sets the runtime for this executor, replacing the default.
    pub fn with_runtime(mut self, runtime: Arc<Runtime>) -> Self {
        self.runtime = runtime;
        self
    }

    /// Sets the secret resolver (CLOACINA-T-0858). Each task that this
    /// executor runs then gets a context that can resolve secrets through
    /// `context.secret(...)`.
    pub fn with_secret_resolver(
        mut self,
        resolver: Option<Arc<dyn cloacina_workflow::secret::SecretResolver>>,
    ) -> Self {
        self.secret_resolver = resolver;
        self
    }

    /// Sets the rule for the secrets that a task reads (CLOACINA-T-1081). With
    /// [`SecretGrantMode::Declared`](crate::security::SecretGrantMode), a task
    /// reads only the secrets that its package declares.
    pub fn with_secret_grants(mut self, mode: crate::security::SecretGrantMode) -> Self {
        self.secret_grants = mode;
        self
    }

    /// Returns a reference to the concurrency semaphore.
    ///
    /// The `TaskHandle` of a task releases and acquires slots of this semaphore
    /// while the task defers.
    pub fn semaphore(&self) -> &Arc<Semaphore> {
        &self.semaphore
    }

    /// Builds the execution context of a task from its dependencies.
    ///
    /// # Arguments
    /// * `claimed_task` - The task that gets the context
    /// * `dependencies` - Task dependencies
    ///
    /// # Returns
    /// Result with the execution context of the task
    async fn build_task_context(
        &self,
        claimed_task: &ClaimedTask,
        dependencies: &[crate::task::TaskNamespace],
    ) -> Result<Context<serde_json::Value>, ExecutorError> {
        // CLOACINA-T-0633: delegate to the shared TaskContextBuilder so the
        // thread executor and the fleet executor resolve dependency context
        // identically (same drift-elimination pattern as TaskResultHandler).
        crate::executor::TaskContextBuilder::new(self.dal.clone())
            .with_secret_resolver(self.secret_resolver.clone())
            .with_secret_grants(self.secret_grants)
            .with_context_limits(self.config.context_limits)
            .build(claimed_task, dependencies)
            .await
    }

    /// Merges two context values.
    ///
    /// For arrays: joins the values and drops duplicates, in order.
    /// For objects: merges recursively (the new value wins for a conflict).
    /// For primitives: the new value wins.
    ///
    /// # Arguments
    /// * `existing` - The current value in the context
    /// * `new` - The new value from the dependency context
    ///
    /// # Returns
    /// The merged value
    ///
    /// CLOACINA-T-0633: forwards to the shared
    /// [`crate::executor::TaskContextBuilder::merge_context_values`]. Only for tests:
    /// the `merge_*` unit tests below call the shared implementation through
    /// this executor. The production path now calls `TaskContextBuilder` directly.
    #[cfg(test)]
    fn merge_context_values(
        existing: &serde_json::Value,
        new: &serde_json::Value,
    ) -> serde_json::Value {
        crate::executor::TaskContextBuilder::merge_context_values(existing, new)
    }

    /// Executes a task within its time limit.
    ///
    /// # Arguments
    /// * `task` - The task implementation to execute
    /// * `context` - The execution context
    ///
    /// # Returns
    /// Result with the updated context or an error
    async fn execute_with_timeout(
        &self,
        task: &dyn Task,
        context: Context<serde_json::Value>,
    ) -> Result<Context<serde_json::Value>, ExecutorError> {
        // CLOACINA-T-1014: the task's own time limit, when it has one, replaces
        // the configured `task_timeout` for this task.
        let limit = task.timeout().unwrap_or(self.config.task_timeout);
        match tokio::time::timeout(limit, task.execute(context)).await {
            // CLOACINA-T-1261: a context error turned into a task error with
            // `?` carries the task id "unknown"; the task is known here.
            Ok(result) => {
                result.map_err(|e| ExecutorError::TaskExecution(e.with_task_id(task.id())))
            }
            Err(_) => Err(ExecutorError::TaskTimeout),
        }
    }

    /// Runs [`execute_with_timeout`] in a race against a cancel signal
    /// from the heartbeat loop. If the heartbeat detects `ClaimLost`, it
    /// sets the channel to `true`. Then the task future drops, and this
    /// function returns [`ExecutorError::ClaimLost`]. This is the "Layer 1"
    /// cancel of CLOACINA-T-0487. On top of it, a task that needs a clean stop
    /// can watch for the cancel through `TaskHandle`.
    async fn execute_with_cancellation(
        &self,
        task: &dyn Task,
        context: Context<serde_json::Value>,
        mut cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Result<Context<serde_json::Value>, ExecutorError> {
        // Convert the watch signal into a bool *before* entering the select!
        // arm body so we don't hold a `watch::Ref` (which is !Send) across
        // the subsequent await.
        let wait_cancelled = async { cancel_rx.wait_for(|&v| v).await.is_ok() };
        // `biased;` gives the task arm priority. When the watch fires, both
        // arms can become ready on the same poll (the task's own
        // `TaskHandle::cancelled()` observes the same signal). Without
        // `biased`, `select!` picks randomly — which races Layer 2's
        // cooperative cleanup against Layer 1's drop. With `biased`, a task
        // that cooperatively handles cancellation runs to completion; a
        // task that ignores the signal still falls through to Layer 1
        // because its arm stays `Pending` while the cancel arm is ready.
        tokio::select! {
            biased;
            r = self.execute_with_timeout(task, context) => r,
            fired = wait_cancelled => {
                if fired {
                    Err(ExecutorError::ClaimLost)
                } else {
                    // Sender dropped without firing — the heartbeat was
                    // aborted via the success/failure path. Never resolve on
                    // this arm so the task future can complete normally.
                    std::future::pending().await
                }
            }
        }
    }

    /// Pins the execution to the package version of the loaded task, or
    /// checks its current pin (CLOACINA-T-1137). The first task of an
    /// execution writes the pin. A later task whose pin names a version other
    /// than the loaded one gets an error that names both. A task from
    /// no package (macros, embedded use) has no version and gets no pin.
    async fn check_version_pin(
        &self,
        event: &TaskReadyEvent,
        namespace: &crate::task::TaskNamespace,
    ) -> Result<(), String> {
        let Some(loaded) = self.runtime.task_version(namespace) else {
            return Ok(());
        };
        let pin = self
            .dal
            .workflow_packages()
            .pin_execution_to_version(
                event.workflow_execution_id,
                &namespace.package_name,
                UniversalUuid(loaded.package_id),
                &loaded.version,
            )
            .await
            .map_err(|e| {
                format!(
                    "Version pin of package `{}` failed: {}",
                    namespace.package_name, e
                )
            })?;
        if pin.package_id.0 == loaded.package_id {
            return Ok(());
        }
        Err(format!(
            "Execution {} is pinned to version {} of package `{}`, but version {} is loaded: \
             the task does not run on another version",
            event.workflow_execution_id, pin.version, namespace.package_name, loaded.version
        ))
    }

    // CLOACINA-T-0630: the post-execution helpers that used to live here —
    // `save_task_context`, `complete_task_transaction`, `should_retry_task`,
    // `is_transient_error`, `schedule_task_retry` — moved to
    // `crate::executor::result_handler::TaskResultHandler` so the upcoming
    // fleet executor can share the same state-write sequence. See
    // `result_handler.rs` for the (verbatim) implementations.
}

impl Clone for ThreadTaskExecutor {
    fn clone(&self) -> Self {
        Self {
            database: self.database.clone(),
            dal: self.dal.clone(),
            task_registry: Arc::clone(&self.task_registry),
            runtime: Arc::clone(&self.runtime),
            instance_id: self.instance_id,
            config: self.config.clone(),
            // Shared semaphore — clones coordinate on the same concurrency limit
            semaphore: Arc::clone(&self.semaphore),
            // Counters are now Arc<AtomicU64> so clones share the same
            // running totals; CLOACINA-T-0630 also shares them with the
            // result_handler.
            total_executed: Arc::clone(&self.total_executed),
            total_failed: Arc::clone(&self.total_failed),
            result_handler: self.result_handler.clone(),
            secret_resolver: self.secret_resolver.clone(),
            secret_grants: self.secret_grants,
        }
    }
}

/// The reason and the message of a task that fails before it runs.
///
/// `reason` is the bounded label of `cloacina_tasks_total`. `message` goes to
/// `last_error` of the task row and to the result of the dispatch.
struct PreRunFailure {
    reason: &'static str,
    message: String,
}

/// The steps of `TaskExecutor::execute` for `ThreadTaskExecutor`
/// (CLOACINA-T-1442). Each step keeps the database calls, the log lines and
/// the error texts of the function that it came from, in the same order.
impl ThreadTaskExecutor {
    /// The runner ID for the claim-guarded state writes: the instance ID when
    /// `enable_claiming` is true, else `None`.
    fn claim_runner_id(&self) -> Option<UniversalUuid> {
        if self.config.enable_claiming {
            Some(self.instance_id)
        } else {
            None
        }
    }

    /// Step 1: takes a concurrency slot, without a wait. On an error, this
    /// step releases the turn of the dispatch.
    fn take_slot(
        &self,
        event: &TaskReadyEvent,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, DispatchError> {
        // CLOACINA-T-1045: take a concurrency slot first, without waiting,
        // and hold it for the duration of the execution. With no free slot
        // the task is not claimed: it stays Ready in the queue, and the next
        // scheduler pass orders it again among all waiting tasks. A dispatch
        // that waited here for a slot would hold its place ahead of more
        // important work that became ready later.
        match self.semaphore.clone().try_acquire_owned() {
            Ok(permit) => Ok(permit),
            Err(tokio::sync::TryAcquireError::NoPermits) => {
                event.admission.release();
                Err(DispatchError::NoCapacity(
                    "no free slot in the in-process executor".into(),
                ))
            }
            Err(tokio::sync::TryAcquireError::Closed) => {
                event.admission.release();
                Err(DispatchError::ExecutorNotFound("semaphore closed".into()))
            }
        }
    }

    /// Step 2: claims the task for this runner when `enable_claiming` is true.
    ///
    /// Returns `true` when the task can run: this runner has the claim, or
    /// `enable_claiming` is false. Returns `false` when another runner has
    /// the claim, or when the claim fails. Then the caller skips the task.
    async fn claim(&self, event: &TaskReadyEvent) -> bool {
        if !self.config.enable_claiming {
            return true;
        }
        use crate::dal::unified::task_execution::RunnerClaimResult;
        let claim_result = self
            .dal
            .task_execution()
            .claim_for_runner(event.task_execution_id, self.instance_id)
            .await;

        match claim_result {
            Ok(RunnerClaimResult::Claimed) => {
                metrics::counter!(
                    "cloacina_scheduler_claim_attempts_total",
                    "outcome" => "claimed",
                )
                .increment(1);
                tracing::debug!(
                    task_id = %event.task_execution_id,
                    runner_id = %self.instance_id,
                    "Task claimed for execution"
                );
                true
            }
            Ok(RunnerClaimResult::AlreadyClaimed) => {
                metrics::counter!(
                    "cloacina_scheduler_claim_attempts_total",
                    "outcome" => "contended",
                )
                .increment(1);
                tracing::debug!(
                    task_id = %event.task_execution_id,
                    "Task already claimed by another runner — skipping"
                );
                false
            }
            Err(e) => {
                // Fail CLOSED (CLOACINA-T-0914): executing without a claim
                // means no heartbeat guard, claim-guarded terminal writes
                // that match nothing, and a genuine double-run window on
                // Postgres. The task stays Ready with claimed_by NULL, so
                // the scheduler re-selects it next tick — a transient DB
                // error costs one dispatch cycle, not correctness.
                metrics::counter!(
                    "cloacina_scheduler_claim_attempts_total",
                    "outcome" => "error",
                )
                .increment(1);
                tracing::warn!(
                    task_id = %event.task_execution_id,
                    error = %e,
                    "Failed to claim task — skipping dispatch (will retry next tick)"
                );
                false
            }
        }
    }

    /// Step 4: sets the status of the workflow execution to `Running`. A
    /// failure logs a warning.
    async fn mark_workflow_running(&self, event: &TaskReadyEvent) {
        // Surface the workflow execution as Running once a task of it is being
        // executed (parity with the fleet path; CLOACINA-T-0639). Workflow
        // executions otherwise go Pending → Completed directly — the completion
        // guards accept any non-terminal status — so a long in-process run would
        // read Pending the whole time. Best-effort + idempotent (only ever
        // Pending→Running or Running→Running, since the scheduler only dispatches
        // tasks for active executions).
        if let Err(e) = self
            .dal
            .workflow_execution()
            .update_status(event.workflow_execution_id, "Running")
            .await
        {
            tracing::warn!(
                workflow_id = %event.workflow_execution_id,
                error = %e,
                "Failed to mark workflow execution Running"
            );
        }
    }

    /// Step 5: starts the background heartbeat when `enable_claiming` is
    /// true. Returns `None` when it is false.
    ///
    /// The heartbeat sets `cancel_tx` to `true` when it finds that this
    /// runner does not have the claim (CLOACINA-T-0487).
    fn start_heartbeat(
        &self,
        event: &TaskReadyEvent,
        cancel_tx: &tokio::sync::watch::Sender<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !self.config.enable_claiming {
            return None;
        }
        Some(tokio::spawn(heartbeat_loop(
            self.dal.clone(),
            event.task_execution_id,
            self.instance_id,
            self.config.heartbeat_interval,
            cancel_tx.clone(),
        )))
    }

    /// Step 6: stamps `started_at` of the task. A failure logs a warning.
    async fn stamp_started(&self, event: &TaskReadyEvent) {
        // Stamp started_at now that the slot is acquired and execution is about
        // to begin — so a task's duration reflects real work, not time spent
        // waiting for a concurrency slot. The claiming path may already have set
        // it; mark_started is a no-op when started_at is non-NULL. (The embedded
        // path otherwise leaves it NULL, breaking the per-task timeline.)
        // Best-effort.
        if let Err(e) = self
            .dal
            .task_execution()
            .mark_started(event.task_execution_id)
            .await
        {
            tracing::warn!(
                task_id = %event.task_execution_id,
                error = %e,
                "Failed to stamp task started_at"
            );
        }
    }

    /// Step 7: finds the task in the runtime, checks the version pin, and
    /// builds the input context, in this order.
    ///
    /// Returns the task and its context, or the first failure.
    async fn prepare_task(
        &self,
        event: &TaskReadyEvent,
        claimed_task: &ClaimedTask,
    ) -> Result<(Arc<dyn Task>, Context<serde_json::Value>), PreRunFailure> {
        // Resolve task from global registry
        let namespace = parse_namespace(&claimed_task.task_name).map_err(|e| PreRunFailure {
            reason: "validation_failed",
            message: format!("Invalid namespace: {}", e),
        })?;

        let task = self
            .runtime
            .get_task(&namespace)
            .ok_or_else(|| PreRunFailure {
                reason: "task_not_found",
                message: format!("Task not found: {}", claimed_task.task_name),
            })?;

        // CLOACINA-T-1137: an execution runs all its tasks on the package
        // version its first task ran on. A task whose pinned version is not
        // the one loaded now fails; it does not run the code of another
        // version.
        self.check_version_pin(event, &namespace)
            .await
            .map_err(|message| PreRunFailure {
                reason: "task_not_found",
                message,
            })?;

        // Build context for execution
        let dependencies = task.dependencies();
        let context = self
            .build_task_context(claimed_task, dependencies)
            .await
            .map_err(|e| PreRunFailure {
                // The task is marked failed with no retry, which is also what
                // an input context over the size limit needs (CLOACINA-T-1047).
                reason: match &e {
                    ExecutorError::ContextTooLarge { .. } => "context_too_large",
                    _ => "context_load_failed",
                },
                message: format!("Context build failed: {}", e),
            })?;
        Ok((task, context))
    }

    /// The exit of step 7: counts the failed task, marks it Failed, and gives
    /// the failure result.
    ///
    /// This exit does not reach `TaskResultHandler::handle_outcome`, so count
    /// the failed task here (CLOACINA-T-1024).
    async fn fail_before_run(
        &self,
        event: &TaskReadyEvent,
        claimed_task: &ClaimedTask,
        failure: PreRunFailure,
        start: Instant,
    ) -> ExecutionResult {
        self.total_failed.fetch_add(1, Ordering::SeqCst);
        super::result_handler::record_task_outcome(
            &self.dal,
            &claimed_task.task_name,
            "failed",
            failure.reason,
        );
        self.mark_failed_reliably(
            event.task_execution_id,
            &failure.message,
            self.claim_runner_id(),
        )
        .await;
        ExecutionResult::failure(event.task_execution_id, failure.message, start.elapsed())
    }

    /// Step 8: runs the task in the span of its attempt.
    ///
    /// A task that needs a handle runs through `Self::run_with_handle`.
    /// Another task holds `permit` until it ends.
    async fn run_task(
        &self,
        event: &TaskReadyEvent,
        task: &dyn Task,
        context: Context<serde_json::Value>,
        permit: tokio::sync::OwnedSemaphorePermit,
        cancel_rx: &tokio::sync::watch::Receiver<bool>,
    ) -> Result<Context<serde_json::Value>, ExecutorError> {
        // `cloacina_active_tasks` is SQL-derived in the scheduler tick
        // (see `SchedulerLoop::process_active_executions`); no
        // increment/decrement here because a panic between the two would
        // leak the gauge permanently. CLOACINA-T-0589 / mirrors CLOACINA-T-0534.

        // CLOACINA-T-1024: the span around the task call. A log line written
        // while the task runs carries the ids of this attempt.
        let task_span = crate::task_logs::task_span(
            self.dal.tenant_label(),
            &event.task_name,
            &event.workflow_execution_id.to_string(),
            event.attempt,
            None,
        );

        // Execute the task — if it requires a handle, wrap execution with
        // task-local storage so the macro-generated code can access it.
        if task.requires_handle() {
            self.run_with_handle(event, task, context, permit, cancel_rx, task_span)
                .await
        } else {
            // No handle needed — permit is held as _permit for the duration.
            let _permit = permit;
            self.execute_with_cancellation(task, context, cancel_rx.clone())
                .instrument(task_span)
                .await
        }
    }

    /// Step 8 for a task that needs a handle. The handle owns the slot, and
    /// the deferral registry publishes it while the task runs.
    ///
    /// The function sets `sub_status` to Active before the run and clears it
    /// after the run, best effort.
    async fn run_with_handle(
        &self,
        event: &TaskReadyEvent,
        task: &dyn Task,
        context: Context<serde_json::Value>,
        permit: tokio::sync::OwnedSemaphorePermit,
        cancel_rx: &tokio::sync::watch::Receiver<bool>,
        task_span: tracing::Span,
    ) -> Result<Context<serde_json::Value>, ExecutorError> {
        let slot_token = SlotToken::new(permit, self.semaphore.clone());
        let handle = TaskHandle::with_dal_and_cancel(
            slot_token,
            event.task_execution_id,
            self.dal.clone(),
            cancel_rx.clone(),
        );

        // Set initial sub_status to Active
        if let Err(e) = self
            .dal
            .task_execution()
            .set_sub_status(event.task_execution_id, Some("Active"))
            .await
        {
            tracing::warn!(
                task_execution_id = %event.task_execution_id,
                error = %e,
                "Failed to set initial sub_status to Active"
            );
        }

        // CLOACINA-T-0897: publish this task's slot so a PACKAGED task that
        // calls `defer_until` can reach it through the CloacinaHost
        // callback channel — that callback lands on a blocking-pool thread
        // where the task-local handle below is invisible. Same `Arc`, so
        // there is still exactly one SlotToken.
        super::deferral_registry::register(
            event.task_execution_id,
            handle.slot_handle(),
            self.dal.clone(),
        );

        let (result, _returned_handle) = with_task_handle(
            handle,
            self.execute_with_cancellation(task, context, cancel_rx.clone())
                .instrument(task_span),
        )
        .await;

        // Unregister unconditionally: a later callback for this id must
        // find nothing and get a typed error rather than touch a dead slot.
        super::deferral_registry::deregister(&event.task_execution_id);

        // Clear sub_status when task completes
        if let Err(e) = self
            .dal
            .task_execution()
            .set_sub_status(event.task_execution_id, None)
            .await
        {
            tracing::warn!(
                task_execution_id = %event.task_execution_id,
                error = %e,
                "Failed to clear sub_status after execution"
            );
        }

        // The returned handle (and its slot token) is dropped here,
        // releasing the permit if still held.
        result
    }

    /// Step 11: releases the claim of this runner when `enable_claiming` is
    /// true, best effort. It releases the claim on success, failure or retry.
    async fn release_claim(&self, event: &TaskReadyEvent) {
        if self.config.enable_claiming
            && let Err(e) = self
                .dal
                .task_execution()
                .release_runner_claim(event.task_execution_id, self.instance_id)
                .await
        {
            tracing::warn!(
                task_id = %event.task_execution_id,
                error = %e,
                "Failed to release runner claim"
            );
        }
    }
}

/// The heartbeat of a claimed task. At each `interval`, it writes the
/// heartbeat of `runner_id`. When `runner_id` does not have the claim, it
/// sets `cancel_tx` to `true` and stops. A database error writes a warning, and the loop
/// continues.
async fn heartbeat_loop(
    dal: DAL,
    task_id: UniversalUuid,
    runner_id: UniversalUuid,
    interval: std::time::Duration,
    cancel_tx: tokio::sync::watch::Sender<bool>,
) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        match dal.task_execution().heartbeat(task_id, runner_id).await {
            Ok(crate::dal::unified::task_execution::HeartbeatResult::Ok) => {
                metrics::counter!("cloacina_scheduler_heartbeat_writes_total").increment(1);
                tracing::trace!(task_id = %task_id, "Heartbeat sent");
            }
            Ok(crate::dal::unified::task_execution::HeartbeatResult::ClaimLost) => {
                tracing::warn!(
                    task_id = %task_id,
                    "Heartbeat failed — claim lost, signaling cancellation"
                );
                let _ = cancel_tx.send(true);
                break;
            }
            Err(e) => {
                tracing::warn!(
                    task_id = %task_id,
                    error = %e,
                    "Heartbeat error"
                );
            }
        }
    }
}

/// Step 9: stops the heartbeat, and waits for it at most 100 ms.
async fn stop_heartbeat(heartbeat_handle: Option<tokio::task::JoinHandle<()>>) {
    // COR-08: actually wait for the heartbeat task to finish so the
    // synchronous-close contract holds. Without the bounded await,
    // an in-flight `dal.task_execution().heartbeat(...)` could still
    // be racing the final `mark_completed` write — confusing the
    // claim-loss path. 100ms is plenty: the heartbeat loop's only
    // await point is the DAL call, and after `abort()` it cooperates
    // immediately at the next `tokio::select!` poll.
    if let Some(handle) = heartbeat_handle {
        handle.abort();
        let _ = tokio::time::timeout(std::time::Duration::from_millis(100), handle).await;
    }
}

/// Implementation of the TaskExecutor trait of the dispatcher.
///
/// With it, the dispatcher can send task events to ThreadTaskExecutor directly.
/// The executor does not poll the database for them.
#[async_trait]
impl TaskExecutor for ThreadTaskExecutor {
    /// Runs the task of `event` on this process, and gives its result.
    ///
    /// # Steps
    ///
    /// 1. Take a concurrency slot, without a wait (`ThreadTaskExecutor::take_slot`).
    /// 2. When `enable_claiming` is true, claim the task for this runner
    ///    (`ThreadTaskExecutor::claim`). If the claim does not occur, return `Skipped`.
    /// 3. Release the turn of the dispatch.
    /// 4. Set the workflow execution to Running.
    /// 5. When `enable_claiming` is true, start the heartbeat.
    /// 6. Stamp `started_at` of the task.
    /// 7. Find the task, check the version pin, and build the input context
    ///    (`ThreadTaskExecutor::prepare_task`). If one of these fails, mark
    ///    the task Failed and return `Failed` (`ThreadTaskExecutor::fail_before_run`).
    /// 8. Run the task in its time limit, in a race against the cancel
    ///    signal (`ThreadTaskExecutor::run_task`).
    /// 9. Stop the heartbeat.
    /// 10. Give the outcome to the shared `TaskResultHandler`. It writes the
    ///     state, the retry, the output context and the counters.
    /// 11. When `enable_claiming` is true, release the claim.
    ///
    /// # Invariants
    ///
    /// - The function does not wait for a slot. Without a free slot, it does
    ///   not claim the task, and the task stays Ready.
    /// - When `enable_claiming` is true, the task runs only with a claim of
    ///   this runner. If the claim write fails, the task does not run
    ///   (CLOACINA-T-0914).
    /// - The slot stays taken from step 1 until the task ends. A task with
    ///   a handle can give its slot back while it defers.
    /// - The heartbeat stops before step 10, so that a heartbeat write does
    ///   not race the last state write.
    /// - The database writes occur in the order of the steps. Step 8 writes
    ///   `sub_status` only for a task with a handle.
    /// - A failure of a best-effort write (steps 4, 6 and 11, and the
    ///   `sub_status` writes) logs a warning. It does not stop the task.
    /// - A failure in step 7 returns before steps 9 and 11.
    ///
    /// # Errors
    ///
    /// - `DispatchError::NoCapacity` when no slot is free.
    /// - `DispatchError::ExecutorNotFound` when the semaphore does not give
    ///   permits.
    ///
    /// Each other outcome is `Ok`: `Skipped`, `Failed`, `Retry` or
    /// `Completed`. A failure of the task is not an error of the dispatch.
    ///
    /// # Locking
    ///
    /// - The slot is a permit of the semaphore of this executor. Clones of
    ///   the executor share the semaphore.
    /// - The claim is the `claimed_by` column of the task row. The heartbeat
    ///   writes it again at each `heartbeat_interval`. When the heartbeat
    ///   finds that this runner does not have the claim, it sends the cancel
    ///   signal. Then the
    ///   task future stops, or the task stops itself through its
    ///   `TaskHandle` (CLOACINA-T-0487).
    /// - The function holds no mutex across an `await`.
    async fn execute(&self, event: TaskReadyEvent) -> Result<ExecutionResult, DispatchError> {
        let start = Instant::now();
        let permit = self.take_slot(&event)?;

        // If claiming is enabled, try to claim the task before executing.
        // If another runner already claimed it, skip silently.
        if !self.claim(&event).await {
            return Ok(ExecutionResult::skipped(event.task_execution_id));
        }

        // CLOACINA-T-1045: the slot is taken and the task is claimed. The
        // next dispatch of the pass may decide about its own slot.
        event.admission.release();

        self.mark_workflow_running(&event).await;

        // Cancellation channel — the heartbeat loop flips this to `true` if
        // it detects `ClaimLost`. The execution future races against it via
        // `execute_with_cancellation` (Layer 1), and tasks holding a
        // `TaskHandle` can observe it cooperatively via
        // `TaskHandle::is_cancelled` / `cancelled()` (Layer 2). See CLOACINA-T-0487.
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let heartbeat_handle = self.start_heartbeat(&event, &cancel_tx);

        self.stamp_started(&event).await;

        // Convert TaskReadyEvent to ClaimedTask format
        let claimed_task = ClaimedTask {
            task_execution_id: event.task_execution_id,
            workflow_execution_id: event.workflow_execution_id,
            task_name: event.task_name.clone(),
            attempt: event.attempt,
        };

        let (task, context) = match self.prepare_task(&event, &claimed_task).await {
            Ok(prepared) => prepared,
            Err(failure) => {
                return Ok(self
                    .fail_before_run(&event, &claimed_task, failure, start)
                    .await);
            }
        };

        let execution_result = self
            .run_task(&event, task.as_ref(), context, permit, &cancel_rx)
            .await;
        // Drop the local cancel sender so that, once the heartbeat task's
        // clone is aborted, receivers can observe the channel close rather
        // than hang forever. (Not strictly required since the select! arm
        // already holds the last ref during execution, but makes the
        // post-execution state tidier for debugging.)
        drop(cancel_tx);
        let duration = start.elapsed();
        // `cloacina_task_duration_seconds` is recorded by the shared
        // `TaskResultHandler::handle_outcome` below, so the fleet path records
        // it too (CLOACINA-T-1024). Do not record it here as well.
        // No `cloacina_active_tasks.decrement()` — SQL-derived in the
        // scheduler tick. See CLOACINA-T-0589.

        // Stop heartbeat and release claim after execution (success or failure).
        stop_heartbeat(heartbeat_handle).await;

        // Delegate post-execution handling (status writes, retry decision,
        // context persistence, counters, logging) to the shared
        // `TaskResultHandler` (CLOACINA-T-0630). The fleet executor (CLOACINA-T-0633) will use
        // an analogous handler to reconcile agent-reported results so the
        // two paths share one state-write sequence by construction.
        let retry_policy = task.retry_policy();
        let result = Ok(self
            .result_handler
            .handle_outcome(
                &event,
                &claimed_task,
                execution_result,
                &retry_policy,
                duration,
            )
            .await);

        self.release_claim(&event).await;

        result
    }

    fn has_capacity(&self) -> bool {
        self.semaphore.available_permits() > 0
    }

    fn metrics(&self) -> ExecutorMetrics {
        let available = self.semaphore.available_permits();
        let active = self.config.max_concurrent_tasks.saturating_sub(available);
        ExecutorMetrics {
            active_tasks: active,
            max_concurrent: self.config.max_concurrent_tasks,
            total_executed: self.total_executed.load(Ordering::SeqCst),
            total_failed: self.total_failed.load(Ordering::SeqCst),
            avg_duration_ms: self.result_handler.avg_duration_ms(),
        }
    }

    fn name(&self) -> &str {
        "ThreadTaskExecutor"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::result_handler::failure_reason;
    use serde_json::json;

    // -----------------------------------------------------------------------
    // failure_reason — bounded reason label for cloacina_tasks_total
    // -----------------------------------------------------------------------

    #[test]
    fn failure_reason_covers_every_variant_with_bounded_values() {
        use crate::error::TaskError;

        let cases: Vec<(ExecutorError, &str)> = vec![
            (ExecutorError::TaskTimeout, "timeout"),
            (
                ExecutorError::TaskExecution(TaskError::ExecutionFailed {
                    message: "boom".into(),
                    task_id: "t".into(),
                    timestamp: chrono::Utc::now(),
                }),
                "task_error",
            ),
            (
                ExecutorError::Validation(crate::error::ValidationError::InvalidTaskName(
                    "x".into(),
                )),
                "validation_failed",
            ),
            (
                ExecutorError::ConnectionPool("pool exhausted".into()),
                "infrastructure",
            ),
            (
                // COR-11: ContextLoadFailed now surfaces under its own
                // bounded reason value, distinct from the generic
                // `infrastructure` bucket.
                ExecutorError::ContextLoadFailed("bad".into()),
                "context_load_failed",
            ),
            (
                ExecutorError::TaskNotFound("missing".into()),
                "task_not_found",
            ),
            (ExecutorError::ClaimLost, "claim_lost"),
            (ExecutorError::InvalidScope("scope".into()), "unknown"),
        ];

        let allowed: std::collections::HashSet<&'static str> = [
            "timeout",
            "task_error",
            "validation_failed",
            "infrastructure",
            "context_load_failed",
            "task_not_found",
            "claim_lost",
            "unknown",
        ]
        .into_iter()
        .collect();

        for (err, expected) in cases {
            let got = failure_reason(&err);
            assert_eq!(got, expected, "wrong reason for {:?}", err);
            assert!(
                allowed.contains(got),
                "reason {} is not in the bounded set",
                got
            );
        }
    }

    // -----------------------------------------------------------------------
    // merge_context_values tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_merge_primitives_latest_wins() {
        let existing = json!(42);
        let new = json!(99);
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!(99));
    }

    #[test]
    fn test_merge_string_latest_wins() {
        let existing = json!("old");
        let new = json!("new");
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!("new"));
    }

    #[test]
    fn test_merge_different_types_latest_wins() {
        let existing = json!(42);
        let new = json!("now_a_string");
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!("now_a_string"));
    }

    #[test]
    fn test_merge_arrays_deduplicates() {
        let existing = json!([1, 2, 3]);
        let new = json!([2, 3, 4, 5]);
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!([1, 2, 3, 4, 5]));
    }

    #[test]
    fn test_merge_arrays_no_overlap() {
        let existing = json!(["a", "b"]);
        let new = json!(["c", "d"]);
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!(["a", "b", "c", "d"]));
    }

    #[test]
    fn test_merge_arrays_complete_overlap() {
        let existing = json!([1, 2, 3]);
        let new = json!([1, 2, 3]);
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!([1, 2, 3]));
    }

    #[test]
    fn test_merge_objects_no_conflict() {
        let existing = json!({"a": 1, "b": 2});
        let new = json!({"c": 3, "d": 4});
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!({"a": 1, "b": 2, "c": 3, "d": 4}));
    }

    #[test]
    fn test_merge_objects_conflicting_keys() {
        let existing = json!({"a": 1, "b": "old"});
        let new = json!({"b": "new", "c": 3});
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!({"a": 1, "b": "new", "c": 3}));
    }

    #[test]
    fn test_merge_objects_recursive() {
        let existing = json!({"nested": {"x": 1, "y": 2}});
        let new = json!({"nested": {"y": 99, "z": 3}});
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!({"nested": {"x": 1, "y": 99, "z": 3}}));
    }

    #[test]
    fn test_merge_nested_arrays_in_objects() {
        let existing = json!({"items": [1, 2]});
        let new = json!({"items": [2, 3]});
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!({"items": [1, 2, 3]}));
    }

    #[test]
    fn test_merge_null_latest_wins() {
        let existing = json!(42);
        let new = json!(null);
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!(null));
    }

    #[test]
    fn test_merge_bool_latest_wins() {
        let existing = json!(true);
        let new = json!(false);
        let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
        assert_eq!(merged, json!(false));
    }

    // -----------------------------------------------------------------------
    // Tests requiring SQLite (executor construction uses in-memory SQLite)
    // -----------------------------------------------------------------------
    #[cfg(feature = "sqlite")]
    mod sqlite_tests {
        use super::*;

        fn test_executor() -> ThreadTaskExecutor {
            let db = Database::new("sqlite://:memory:", "", 1);
            let registry = Arc::new(TaskRegistry::new());
            let config = ExecutorConfig::default();
            ThreadTaskExecutor::new(db, registry, config)
        }

        // is_transient_* tests moved to result_handler.rs in CLOACINA-T-0630 (the
        // function lives on `TaskResultHandler` now).

        // -----------------------------------------------------------------------
        // ThreadTaskExecutor construction and metrics tests
        // -----------------------------------------------------------------------

        #[test]
        fn test_executor_has_capacity_initially() {
            let exec = test_executor();
            assert!(exec.has_capacity());
        }

        #[test]
        fn test_executor_metrics_initial() {
            let exec = test_executor();
            let metrics = exec.metrics();
            assert_eq!(metrics.active_tasks, 0);
            assert_eq!(metrics.max_concurrent, 4);
            assert_eq!(metrics.total_executed, 0);
            assert_eq!(metrics.total_failed, 0);
        }

        #[test]
        fn test_executor_name() {
            let exec = test_executor();
            assert_eq!(exec.name(), "ThreadTaskExecutor");
        }

        #[test]
        fn test_executor_clone_shares_semaphore() {
            let exec = test_executor();
            let cloned = exec.clone();
            // Both should share the same semaphore, so available permits should match
            assert_eq!(
                exec.semaphore().available_permits(),
                cloned.semaphore().available_permits()
            );
        }

        #[test]
        fn test_executor_custom_config() {
            let db = Database::new("sqlite://:memory:", "", 1);
            let registry = Arc::new(TaskRegistry::new());
            let config = ExecutorConfig {
                max_concurrent_tasks: 8,
                task_timeout: std::time::Duration::from_secs(60),
                enable_claiming: false,
                heartbeat_interval: std::time::Duration::from_secs(5),
                ..ExecutorConfig::default()
            };
            let exec = ThreadTaskExecutor::new(db, registry, config);
            let metrics = exec.metrics();
            assert_eq!(metrics.max_concurrent, 8);
            assert_eq!(exec.semaphore().available_permits(), 8);
        }

        // -----------------------------------------------------------------------
        // CLOACINA-T-1014: a task's own time limit replaces `task_timeout`
        // -----------------------------------------------------------------------

        /// A task that sleeps, with an optional time limit of its own.
        struct SleepTask {
            sleep: std::time::Duration,
            own_limit: Option<std::time::Duration>,
        }

        #[async_trait]
        impl Task for SleepTask {
            async fn execute(
                &self,
                context: Context<serde_json::Value>,
            ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
                tokio::time::sleep(self.sleep).await;
                Ok(context)
            }
            fn id(&self) -> &str {
                "sleep_task"
            }
            fn dependencies(&self) -> &[crate::task::TaskNamespace] {
                &[]
            }
            fn timeout(&self) -> Option<std::time::Duration> {
                self.own_limit
            }
        }

        fn executor_with_task_timeout(task_timeout: std::time::Duration) -> ThreadTaskExecutor {
            let db = Database::new("sqlite://:memory:", "", 1);
            let registry = Arc::new(TaskRegistry::new());
            let config = ExecutorConfig {
                task_timeout,
                ..ExecutorConfig::default()
            };
            ThreadTaskExecutor::new(db, registry, config)
        }

        // Real time with short durations: the limits here are milliseconds
        // where a deployment has minutes. The rule under test is which limit
        // applies, not its size.
        const MS: fn(u64) -> std::time::Duration = std::time::Duration::from_millis;

        #[tokio::test]
        async fn a_task_limit_longer_than_the_configured_one_is_honoured() {
            // Configured limit 50 ms; the task asks for 5 s and runs 300 ms.
            let exec = executor_with_task_timeout(MS(50));
            let task = SleepTask {
                sleep: MS(300),
                own_limit: Some(MS(5000)),
            };
            let result = exec.execute_with_timeout(&task, Context::new()).await;
            assert!(result.is_ok(), "the task's own limit applies: {result:?}");
        }

        #[tokio::test]
        async fn a_task_limit_shorter_than_the_configured_one_is_honoured() {
            let exec = executor_with_task_timeout(MS(5000));
            let task = SleepTask {
                sleep: MS(2000),
                own_limit: Some(MS(50)),
            };
            let result = exec.execute_with_timeout(&task, Context::new()).await;
            assert!(matches!(result, Err(ExecutorError::TaskTimeout)));
        }

        #[tokio::test]
        async fn a_task_with_no_limit_gets_the_configured_one() {
            let exec = executor_with_task_timeout(MS(50));
            let task = SleepTask {
                sleep: MS(2000),
                own_limit: None,
            };
            let result = exec.execute_with_timeout(&task, Context::new()).await;
            assert!(matches!(result, Err(ExecutorError::TaskTimeout)));
        }

        // -----------------------------------------------------------------------
        // CLOACINA-T-1261: a context error from `?` names the task
        // -----------------------------------------------------------------------

        /// A hand-written task whose body turns a context error into a task
        /// error with `?`, as task code does.
        struct ContextErrorTask;

        #[async_trait]
        impl Task for ContextErrorTask {
            async fn execute(
                &self,
                mut context: Context<serde_json::Value>,
            ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
                context.insert("key", json!(1))?;
                context.insert("key", json!(2))?;
                Ok(context)
            }
            fn id(&self) -> &str {
                "context_error_task"
            }
            fn dependencies(&self) -> &[crate::task::TaskNamespace] {
                &[]
            }
        }

        #[tokio::test]
        async fn a_context_error_from_question_mark_carries_the_task_id() {
            let exec = executor_with_task_timeout(MS(5000));
            let result = exec
                .execute_with_timeout(&ContextErrorTask, Context::new())
                .await;
            let Err(ExecutorError::TaskExecution(crate::error::TaskError::ContextError {
                task_id,
                ..
            })) = result
            else {
                panic!("expected a context error: {result:?}");
            };
            assert_eq!(task_id, "context_error_task");
        }

        // -----------------------------------------------------------------------
        // CLOACINA-T-1024: the span around the task call
        // -----------------------------------------------------------------------

        /// A task that writes one log line.
        struct LoggingTask;

        #[async_trait]
        impl Task for LoggingTask {
            async fn execute(
                &self,
                context: Context<serde_json::Value>,
            ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
                tracing::warn!("line from the task body");
                Ok(context)
            }
            fn id(&self) -> &str {
                "log_task"
            }
            fn dependencies(&self) -> &[crate::task::TaskNamespace] {
                &[]
            }
        }

        #[tokio::test]
        async fn a_line_logged_by_a_task_carries_the_ids_of_the_attempt() {
            use crate::models::task_execution::NewTaskExecution;
            use crate::models::workflow_execution::NewWorkflowExecution;
            use crate::task_logs::test_support::LogCapture;

            let url = format!(
                "file:executor_span_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            );
            let db = Database::new(&url, "", 5);
            db.run_migrations().await.expect("migrations");
            let dal = DAL::new(db.clone());

            let task_name = "public::embedded::span_wf::log_task";
            let runtime = Arc::new(Runtime::empty());
            runtime.register_task(parse_namespace(task_name).unwrap(), || {
                Arc::new(LoggingTask)
            });
            let exec = ThreadTaskExecutor::with_runtime_and_registry(
                db,
                Arc::new(TaskRegistry::new()),
                runtime,
                ExecutorConfig {
                    enable_claiming: false,
                    ..ExecutorConfig::default()
                },
            );

            let run = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "span_wf".into(),
                    workflow_version: "1.0".into(),
                    status: "Running".into(),
                    context_id: None,
                })
                .await
                .unwrap();
            let task = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run.id,
                    task_name: task_name.into(),
                    status: "Ready".into(),
                    attempt: 2,
                    max_attempts: 3,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();

            // The test runs on one thread, so the subscriber of this thread
            // sees what the task future logs.
            let capture = LogCapture::default();
            let guard = tracing::subscriber::set_default(capture.subscriber(tracing::Level::WARN));
            let result = TaskExecutor::execute(
                &exec,
                TaskReadyEvent::new(task.id, run.id, task_name.to_string(), 2),
            )
            .await
            .unwrap();
            drop(guard);

            assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Completed);
            let out = capture.text();
            let line = out
                .lines()
                .find(|l| l.contains("line from the task body"))
                .unwrap_or_else(|| panic!("the task's line is in the log: {out}"));
            let ids = format!(
                "task{{tenant=public workflow=span_wf execution_id={} \
                 task=public::embedded::span_wf::log_task attempt=2}}: ",
                run.id
            );
            assert!(line.contains(&ids), "{line}");
        }

        // -----------------------------------------------------------------------
        // CLOACINA-T-1174: a task reads its attempt number
        // -----------------------------------------------------------------------

        /// A task that fails on attempt 1 and passes after. It records each
        /// attempt that it read. It also writes the attempt key, which the handler must drop.
        struct AttemptTask {
            seen: Arc<std::sync::Mutex<Vec<Option<u32>>>>,
        }

        #[async_trait]
        impl Task for AttemptTask {
            async fn execute(
                &self,
                mut context: Context<serde_json::Value>,
            ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
                let attempt = context.attempt();
                self.seen.lock().unwrap().push(attempt);
                if attempt == Some(1) {
                    return Err(crate::error::TaskError::ExecutionFailed {
                        message: "planned failure of attempt 1".into(),
                        task_id: "attempt_task".into(),
                        timestamp: chrono::Utc::now(),
                    });
                }
                context.insert_as("ran_on", attempt).unwrap();
                context
                    .insert_as(cloacina_workflow::TASK_ATTEMPT_KEY, 99)
                    .unwrap();
                Ok(context)
            }
            fn id(&self) -> &str {
                "attempt_task"
            }
            fn dependencies(&self) -> &[crate::task::TaskNamespace] {
                &[]
            }
            fn retry_policy(&self) -> crate::retry::RetryPolicy {
                crate::retry::RetryPolicy::builder()
                    .max_attempts(3)
                    .initial_delay(std::time::Duration::from_millis(1))
                    .build()
            }
        }

        /// Attempt 1 reads 1 and fails, the retry reads 2 and passes, and the
        /// saved context of the task has no attempt number.
        #[tokio::test]
        async fn a_task_reads_its_attempt_and_the_saved_context_does_not_keep_it() {
            use crate::models::task_execution::NewTaskExecution;
            use crate::models::workflow_execution::NewWorkflowExecution;

            let url = format!(
                "file:executor_attempt_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            );
            let db = Database::new(&url, "", 5);
            db.run_migrations().await.expect("migrations");
            let dal = DAL::new(db.clone());

            let task_name = "public::embedded::attempt_wf::attempt_task";
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let runtime = Arc::new(Runtime::empty());
            let task_seen = seen.clone();
            runtime.register_task(parse_namespace(task_name).unwrap(), move || {
                Arc::new(AttemptTask {
                    seen: task_seen.clone(),
                })
            });
            let exec = ThreadTaskExecutor::with_runtime_and_registry(
                db,
                Arc::new(TaskRegistry::new()),
                runtime,
                ExecutorConfig {
                    enable_claiming: false,
                    ..ExecutorConfig::default()
                },
            );

            let run = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "attempt_wf".into(),
                    workflow_version: "1.0".into(),
                    status: "Running".into(),
                    context_id: None,
                })
                .await
                .unwrap();
            let task = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run.id,
                    task_name: task_name.into(),
                    status: "Ready".into(),
                    attempt: 1,
                    max_attempts: 3,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();

            let first = TaskExecutor::execute(
                &exec,
                TaskReadyEvent::new(task.id, run.id, task_name.to_string(), 1),
            )
            .await
            .unwrap();
            assert_eq!(first.status, crate::dispatcher::ExecutionStatus::Retry);
            let row = dal.task_execution().get_by_id(task.id).await.unwrap();
            assert_eq!(row.attempt, 2, "the retry is attempt 2");

            let second = TaskExecutor::execute(
                &exec,
                TaskReadyEvent::new(task.id, run.id, task_name.to_string(), row.attempt),
            )
            .await
            .unwrap();
            assert_eq!(second.status, crate::dispatcher::ExecutionStatus::Completed);
            assert_eq!(seen.lock().unwrap().clone(), vec![Some(1), Some(2)]);

            let metadata = dal
                .task_execution_metadata()
                .get_by_task_execution(task.id)
                .await
                .unwrap();
            let saved = dal
                .context()
                .read::<serde_json::Value>(metadata.context_id.expect("a saved context"))
                .await
                .unwrap();
            assert_eq!(saved.get("ran_on"), Some(&serde_json::json!(2)));
            assert!(
                saved.get(cloacina_workflow::TASK_ATTEMPT_KEY).is_none(),
                "the saved context keeps the attempt: {:?}",
                saved.data()
            );
        }

        // -----------------------------------------------------------------------
        // CLOACINA-T-1474: the mean duration of the finished tasks
        // -----------------------------------------------------------------------

        /// Two tasks that run 100 ms and 300 ms: the mean is 200 ms, plus the
        /// time of the state writes. 0 before the first task finishes.
        #[tokio::test]
        async fn avg_duration_ms_is_the_mean_of_the_finished_tasks() {
            use crate::models::task_execution::NewTaskExecution;
            use crate::models::workflow_execution::NewWorkflowExecution;

            let url = format!(
                "file:executor_avg_duration_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            );
            let db = Database::new(&url, "", 5);
            db.run_migrations().await.expect("migrations");
            let dal = DAL::new(db.clone());

            let runtime = Arc::new(Runtime::empty());
            let tasks = [
                ("public::embedded::avg_wf::short_task", 100),
                ("public::embedded::avg_wf::long_task", 300),
            ];
            for (name, sleep_ms) in tasks {
                runtime.register_task(parse_namespace(name).unwrap(), move || {
                    Arc::new(SleepTask {
                        sleep: MS(sleep_ms),
                        own_limit: None,
                    })
                });
            }
            let exec = ThreadTaskExecutor::with_runtime_and_registry(
                db,
                Arc::new(TaskRegistry::new()),
                runtime,
                ExecutorConfig {
                    enable_claiming: false,
                    ..ExecutorConfig::default()
                },
            );
            assert_eq!(exec.metrics().avg_duration_ms, 0);

            let run = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "avg_wf".into(),
                    workflow_version: "1.0".into(),
                    status: "Running".into(),
                    context_id: None,
                })
                .await
                .unwrap();
            for (name, _) in tasks {
                let task = dal
                    .task_execution()
                    .create(NewTaskExecution {
                        workflow_execution_id: run.id,
                        task_name: name.into(),
                        status: "Ready".into(),
                        attempt: 1,
                        max_attempts: 1,
                        trigger_rules: r#"{"type":"Always"}"#.into(),
                        task_configuration: "{}".into(),
                    })
                    .await
                    .unwrap();
                let result = TaskExecutor::execute(
                    &exec,
                    TaskReadyEvent::new(task.id, run.id, name.to_string(), 1),
                )
                .await
                .unwrap();
                assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Completed);
            }

            let avg = exec.metrics().avg_duration_ms;
            assert!((200..400).contains(&avg), "avg_duration_ms = {avg}");
        }

        // -----------------------------------------------------------------------
        // CLOACINA-T-1137: an in-process execution and an upload
        // -----------------------------------------------------------------------

        /// A task that records which version of its package ran it.
        struct VersionedTask {
            id: &'static str,
            version: &'static str,
            ran: Arc<std::sync::Mutex<Vec<String>>>,
        }

        #[async_trait]
        impl Task for VersionedTask {
            async fn execute(
                &self,
                context: Context<serde_json::Value>,
            ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
                self.ran
                    .lock()
                    .unwrap()
                    .push(format!("{}@{}", self.id, self.version));
                Ok(context)
            }
            fn id(&self) -> &str {
                self.id
            }
            fn dependencies(&self) -> &[crate::task::TaskNamespace] {
                &[]
            }
        }

        /// A built row of package `inproc` at `version`.
        async fn built_row(dal: &DAL, version: &str, digest: &str) -> uuid::Uuid {
            use crate::database::schema::unified::workflow_packages;
            use diesel::prelude::*;
            let metadata = serde_json::from_value(serde_json::json!({
                "package_name": "inproc",
                "workflow_name": "inproc_wf",
                "version": version,
                "description": null,
                "author": null,
                "tasks": [],
                "graph_data": null,
                "architecture": "any",
                "symbols": [],
            }))
            .unwrap();
            let id = dal
                .workflow_packages()
                .store_package_metadata(
                    &uuid::Uuid::new_v4().to_string(),
                    &metadata,
                    crate::models::workflow_packages::StorageType::Database,
                    None,
                )
                .await
                .unwrap();
            let (pid, digest) = (UniversalUuid(id), digest.to_string());
            crate::interact_on_backend!(dal, |conn| {
                diesel::update(workflow_packages::table.find(pid))
                    .set((
                        workflow_packages::build_status.eq("success"),
                        workflow_packages::content_hash.eq(digest),
                    ))
                    .execute(conn)
            })
            .unwrap();
            id
        }

        /// An execution whose first task ran on version 1.0.0 does not run a
        /// task of version 2.0.0 after an upload. The runtime holds one loaded
        /// version for each package, so the task fails with a reason that names
        /// both versions. A new execution runs on 2.0.0.
        #[tokio::test]
        async fn an_in_process_execution_does_not_run_a_task_of_a_newer_version() {
            use crate::database::schema::unified::workflow_packages;
            use crate::database::universal_types::UniversalBool;
            use crate::models::task_execution::NewTaskExecution;
            use crate::models::workflow_execution::NewWorkflowExecution;
            use diesel::prelude::*;

            let url = format!(
                "file:executor_pin_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            );
            let db = Database::new(&url, "", 5);
            db.run_migrations().await.expect("migrations");
            let dal = DAL::new(db.clone());
            let v1 = built_row(&dal, "1.0.0", "digest-1").await;

            let first = "public::inproc::inproc_wf::first";
            let second = "public::inproc::inproc_wf::second";
            let ran = Arc::new(std::sync::Mutex::new(Vec::new()));
            let runtime = Arc::new(Runtime::empty());
            // The reconciler registers each task of a package it loads and
            // records the version the task belongs to.
            let register =
                |name: &str, id: &'static str, version: &'static str, row: uuid::Uuid| {
                    let ran = ran.clone();
                    let ns = parse_namespace(name).unwrap();
                    runtime.register_task(ns.clone(), move || {
                        Arc::new(VersionedTask {
                            id,
                            version,
                            ran: ran.clone(),
                        })
                    });
                    runtime.set_task_version(
                        ns,
                        crate::runtime::LoadedTaskVersion {
                            package_id: row,
                            version: version.to_string(),
                        },
                    );
                };
            register(first, "first", "1.0.0", v1);
            register(second, "second", "1.0.0", v1);
            let exec = ThreadTaskExecutor::with_runtime_and_registry(
                db,
                Arc::new(TaskRegistry::new()),
                runtime.clone(),
                ExecutorConfig {
                    enable_claiming: false,
                    ..ExecutorConfig::default()
                },
            );

            let run = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "inproc_wf".into(),
                    workflow_version: "1.0.0".into(),
                    status: "Running".into(),
                    context_id: None,
                })
                .await
                .unwrap();
            let ready = |name: &str| NewTaskExecution {
                workflow_execution_id: run.id,
                task_name: name.into(),
                status: "Ready".into(),
                attempt: 1,
                max_attempts: 1,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            };

            // The first task runs on version 1.0.0.
            let task = dal.task_execution().create(ready(first)).await.unwrap();
            TaskExecutor::execute(
                &exec,
                TaskReadyEvent::new(task.id, run.id, first.to_string(), 1),
            )
            .await
            .unwrap();

            // Version 2.0.0 is uploaded and built; the reconciler swaps the
            // loaded tasks.
            let pid = UniversalUuid(v1);
            crate::interact_on_backend!(dal, |conn| {
                diesel::update(workflow_packages::table.find(pid))
                    .set(workflow_packages::superseded.eq(UniversalBool(true)))
                    .execute(conn)
            })
            .unwrap();
            let v2 = built_row(&dal, "2.0.0", "digest-2").await;
            runtime.unregister_task(&parse_namespace(first).unwrap());
            runtime.unregister_task(&parse_namespace(second).unwrap());
            register(first, "first", "2.0.0", v2);
            register(second, "second", "2.0.0", v2);

            // The second task of the same execution fails: its execution is
            // pinned to 1.0.0 and 2.0.0 is loaded.
            let task = dal.task_execution().create(ready(second)).await.unwrap();
            TaskExecutor::execute(
                &exec,
                TaskReadyEvent::new(task.id, run.id, second.to_string(), 1),
            )
            .await
            .unwrap();

            assert_eq!(
                ran.lock().unwrap().clone(),
                vec!["first@1.0.0".to_string()],
                "the execution started on 1.0.0 ran a task of another version"
            );
            let row = dal.task_execution().get_by_id(task.id).await.unwrap();
            assert_eq!(row.status, "Failed");
            let reason = row.last_error.unwrap_or_default();
            assert!(
                reason.contains("pinned to version 1.0.0") && reason.contains("version 2.0.0"),
                "the reason names both versions: {reason}"
            );

            // A new execution starts on the loaded version, 2.0.0.
            let run2 = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "inproc_wf".into(),
                    workflow_version: "2.0.0".into(),
                    status: "Running".into(),
                    context_id: None,
                })
                .await
                .unwrap();
            let task = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run2.id,
                    ..ready(first)
                })
                .await
                .unwrap();
            TaskExecutor::execute(
                &exec,
                TaskReadyEvent::new(task.id, run2.id, first.to_string(), 1),
            )
            .await
            .unwrap();
            assert_eq!(
                ran.lock().unwrap().clone(),
                vec!["first@1.0.0".to_string(), "first@2.0.0".to_string()]
            );
        }

        // -----------------------------------------------------------------------
        // CLOACINA-T-1442: each exit of `execute`
        // -----------------------------------------------------------------------

        /// A task that counts its runs. With `handle`, it asks for a
        /// `TaskHandle` and records whether the handle holds the slot.
        struct CountingTask {
            runs: Arc<std::sync::atomic::AtomicUsize>,
            handle: bool,
            slot_held: Arc<std::sync::Mutex<Vec<bool>>>,
        }

        #[async_trait]
        impl Task for CountingTask {
            async fn execute(
                &self,
                context: Context<serde_json::Value>,
            ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
                self.runs.fetch_add(1, Ordering::SeqCst);
                if self.handle {
                    let handle = crate::executor::task_handle::take_task_handle();
                    self.slot_held.lock().unwrap().push(handle.is_slot_held());
                    crate::executor::task_handle::return_task_handle(handle);
                }
                Ok(context)
            }
            fn id(&self) -> &str {
                "counting_task"
            }
            fn dependencies(&self) -> &[crate::task::TaskNamespace] {
                &[]
            }
            fn requires_handle(&self) -> bool {
                self.handle
            }
        }

        /// A migrated SQLite database, a Pending workflow execution and one
        /// Ready task row named `task_name`.
        struct Fixture {
            db: Database,
            dal: DAL,
            run_id: UniversalUuid,
            task_id: UniversalUuid,
            task_name: String,
        }

        async fn fixture(label: &str, task_name: &str) -> Fixture {
            use crate::models::task_execution::NewTaskExecution;
            use crate::models::workflow_execution::NewWorkflowExecution;

            let url = format!(
                "file:executor_{label}_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            );
            let db = Database::new(&url, "", 5);
            db.run_migrations().await.expect("migrations");
            let dal = DAL::new(db.clone());
            let run = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "exit_wf".into(),
                    workflow_version: "1.0".into(),
                    status: "Pending".into(),
                    context_id: None,
                })
                .await
                .unwrap();
            let task = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run.id,
                    task_name: task_name.into(),
                    status: "Ready".into(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();
            Fixture {
                db,
                dal,
                run_id: run.id,
                task_id: task.id,
                task_name: task_name.to_string(),
            }
        }

        const COUNTED: &str = "public::embedded::exit_wf::counting_task";

        /// A runtime with `CountingTask` under `COUNTED`.
        fn counting_runtime(
            handle: bool,
        ) -> (
            Arc<Runtime>,
            Arc<std::sync::atomic::AtomicUsize>,
            Arc<std::sync::Mutex<Vec<bool>>>,
        ) {
            let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let slot_held = Arc::new(std::sync::Mutex::new(Vec::new()));
            let runtime = Arc::new(Runtime::empty());
            let (r, s) = (runs.clone(), slot_held.clone());
            runtime.register_task(parse_namespace(COUNTED).unwrap(), move || {
                Arc::new(CountingTask {
                    runs: r.clone(),
                    handle,
                    slot_held: s.clone(),
                })
            });
            (runtime, runs, slot_held)
        }

        fn executor_on(
            f: &Fixture,
            runtime: Arc<Runtime>,
            config: ExecutorConfig,
        ) -> ThreadTaskExecutor {
            ThreadTaskExecutor::with_runtime_and_registry(
                f.db.clone(),
                Arc::new(TaskRegistry::new()),
                runtime,
                config,
            )
        }

        fn event_for(f: &Fixture) -> TaskReadyEvent {
            TaskReadyEvent::new(f.task_id, f.run_id, f.task_name.clone(), 1)
        }

        /// With no free slot, the executor releases the turn and gives
        /// `NoCapacity`. The task stays Ready, with no claim.
        #[tokio::test]
        async fn with_no_free_slot_the_task_is_not_claimed() {
            let f = fixture("no_slot", COUNTED).await;
            let (runtime, runs, _) = counting_runtime(false);
            let exec = executor_on(
                &f,
                runtime,
                ExecutorConfig {
                    max_concurrent_tasks: 1,
                    ..ExecutorConfig::default()
                },
            );
            let _held = exec.semaphore().clone().try_acquire_owned().unwrap();
            let (admission, released) = crate::dispatcher::Admission::new();

            let result =
                TaskExecutor::execute(&exec, event_for(&f).with_admission(admission)).await;

            assert!(
                matches!(result, Err(DispatchError::NoCapacity(_))),
                "{result:?}"
            );
            assert!(released.await.is_ok(), "the turn is released");
            assert_eq!(runs.load(Ordering::SeqCst), 0);
            let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
            assert_eq!(row.status, "Ready");
            assert_eq!(row.claimed_by, None);
        }

        /// When `enable_claiming` is true, the executor claims the task and
        /// sets the status of the workflow execution. Then it stamps
        /// `started_at`, runs the task, and releases the claim and the slot.
        #[tokio::test]
        async fn with_claiming_the_task_is_claimed_run_and_released() {
            let f = fixture("claim", COUNTED).await;
            let (runtime, runs, _) = counting_runtime(false);
            let exec = executor_on(&f, runtime, ExecutorConfig::default());
            let (admission, released) = crate::dispatcher::Admission::new();

            let result = TaskExecutor::execute(&exec, event_for(&f).with_admission(admission))
                .await
                .unwrap();

            assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Completed);
            assert!(released.await.is_ok(), "the turn is released");
            assert_eq!(runs.load(Ordering::SeqCst), 1);
            let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
            assert_eq!(row.status, "Completed");
            assert!(row.started_at.is_some(), "started_at is stamped");
            assert_eq!(row.claimed_by, None, "the claim is released");
            let run = f
                .dal
                .workflow_execution()
                .get_by_id(f.run_id)
                .await
                .unwrap();
            assert_eq!(run.status, "Running");
            assert_eq!(exec.semaphore().available_permits(), 4);
            assert_eq!(exec.metrics().total_executed, 1);
        }

        /// The executor skips a task that another runner claimed: the task
        /// does not run, and the claim of the other runner stays.
        #[tokio::test]
        async fn a_task_claimed_by_another_runner_is_skipped() {
            let f = fixture("contended", COUNTED).await;
            let other = UniversalUuid::new_v4();
            f.dal
                .task_execution()
                .claim_for_runner(f.task_id, other)
                .await
                .unwrap();
            let (runtime, runs, _) = counting_runtime(false);
            let exec = executor_on(&f, runtime, ExecutorConfig::default());

            let result = TaskExecutor::execute(&exec, event_for(&f)).await.unwrap();

            assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Skipped);
            assert_eq!(runs.load(Ordering::SeqCst), 0);
            let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
            assert_eq!(row.status, "Ready");
            assert_eq!(row.claimed_by, Some(other));
            assert_eq!(exec.semaphore().available_permits(), 4);
        }

        /// Runs `execute` once with claiming off and checks a failure before
        /// the task runs: the result, the row and the failure counter.
        async fn assert_fails_before_the_run(
            f: &Fixture,
            exec: &ThreadTaskExecutor,
            expected_prefix: &str,
        ) {
            let result = TaskExecutor::execute(exec, event_for(f)).await.unwrap();
            assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Failed);
            let error = result.error.unwrap_or_default();
            assert!(error.starts_with(expected_prefix), "{error}");
            let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
            assert_eq!(row.status, "Failed");
            assert_eq!(row.last_error.as_deref(), Some(error.as_str()));
            assert_eq!(exec.metrics().total_failed, 1);
            assert_eq!(exec.semaphore().available_permits(), 4);
        }

        fn no_claiming() -> ExecutorConfig {
            ExecutorConfig {
                enable_claiming: false,
                ..ExecutorConfig::default()
            }
        }

        #[tokio::test]
        async fn a_task_name_that_is_not_a_namespace_fails_the_task() {
            let f = fixture("bad_name", "not_a_namespace").await;
            let (runtime, runs, _) = counting_runtime(false);
            let exec = executor_on(&f, runtime, no_claiming());
            assert_fails_before_the_run(&f, &exec, "Invalid namespace: ").await;
            assert_eq!(runs.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn a_task_that_the_runtime_does_not_have_fails_the_task() {
            let f = fixture("not_found", "public::embedded::exit_wf::missing").await;
            let (runtime, runs, _) = counting_runtime(false);
            let exec = executor_on(&f, runtime, no_claiming());
            assert_fails_before_the_run(
                &f,
                &exec,
                "Task not found: public::embedded::exit_wf::missing",
            )
            .await;
            assert_eq!(runs.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn an_input_context_over_the_limit_fails_the_task() {
            let f = fixture("too_large", COUNTED).await;
            let (runtime, runs, _) = counting_runtime(false);
            let exec = executor_on(
                &f,
                runtime,
                ExecutorConfig {
                    context_limits: crate::executor::context_size::ContextSizeLimits {
                        warn_bytes: 0,
                        max_bytes: 1,
                    },
                    ..no_claiming()
                },
            );
            assert_fails_before_the_run(&f, &exec, "Context build failed: ").await;
            assert_eq!(runs.load(Ordering::SeqCst), 0);
        }

        /// A task that asks for a handle gets one that holds the slot. After
        /// the run, `sub_status` is clear and the slot is free.
        #[tokio::test]
        async fn a_task_with_a_handle_holds_the_slot_and_ends_with_no_sub_status() {
            let f = fixture("handle", COUNTED).await;
            let (runtime, runs, slot_held) = counting_runtime(true);
            let exec = executor_on(&f, runtime, no_claiming());

            let result = TaskExecutor::execute(&exec, event_for(&f)).await.unwrap();

            assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Completed);
            assert_eq!(runs.load(Ordering::SeqCst), 1);
            assert_eq!(slot_held.lock().unwrap().clone(), vec![true]);
            let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
            assert_eq!(row.sub_status, None);
            assert_eq!(exec.semaphore().available_permits(), 4);
        }
    } // mod sqlite_tests

    // -----------------------------------------------------------------------
    // Runtime isolation tests (deadlock prevention)
    // -----------------------------------------------------------------------

    #[cfg(feature = "sqlite")]
    #[test]
    fn test_new_uses_empty_runtime_not_from_global() {
        // ThreadTaskExecutor::new() must NOT call Runtime::from_global() — that
        // was the cause of the deadlock when #[ctor] constructors blocked.
        // Verify the runtime is empty (use_globals = false, no workflows).
        let db = Database::new("sqlite://:memory:", "test", 1);
        let config = ExecutorConfig::default();
        let exec = ThreadTaskExecutor::new(db, Arc::new(TaskRegistry::new()), config);

        // The runtime should be isolated (Runtime::new(), not from_global())
        assert!(
            exec.runtime.workflow_names().is_empty(),
            "new() executor should have an empty runtime with no workflows"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn test_with_runtime_and_registry_uses_provided_runtime() {
        let db = Database::new("sqlite://:memory:", "test", 1);
        let config = ExecutorConfig::default();

        // Create a runtime with a workflow
        let runtime = Arc::new(Runtime::new());
        let wf = crate::workflow::Workflow::new("test_wf");
        runtime.register_workflow("test_wf".to_string(), move || wf.clone());

        let exec = ThreadTaskExecutor::with_runtime_and_registry(
            db,
            Arc::new(TaskRegistry::new()),
            runtime,
            config,
        );

        // Executor should see the workflow via the provided runtime
        assert!(
            exec.runtime.get_workflow("test_wf").is_some(),
            "Executor should use the provided runtime"
        );
    }
}
