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

use super::context_merge::TaskInput;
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
    /// CLOACINA-T-1639: the reconciler of the runner. It gives the tasks of
    /// the package version that an execution started on. The slot is empty
    /// when the runner has no reconciler.
    reconciler: crate::registry::reconciler::ReconcilerSlot,
}

impl ThreadTaskExecutor {
    /// COLLIERY-I-0139: a terminal state write must never get lost silently. A
    /// lost `mark_failed` leaves the task row Running forever and stops the
    /// workflow. This function retries on transient DB contention and while the
    /// pool gives no connection, and logs an error after the last try.
    async fn mark_failed_reliably(
        &self,
        task_execution_id: UniversalUuid,
        error_msg: &str,
        runner_id: Option<UniversalUuid>,
    ) {
        let result = super::result_handler::retry_state_write(true, || async {
            self.dal
                .task_execution()
                .mark_failed(task_execution_id, error_msg, runner_id)
                .await
        })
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
            reconciler: Default::default(),
        }
    }

    /// Shares the slot of the reconciler of the runner (CLOACINA-T-1639).
    pub(crate) fn with_reconciler_slot(
        mut self,
        slot: crate::registry::reconciler::ReconcilerSlot,
    ) -> Self {
        self.reconciler = slot;
        self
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
    /// Result with the execution context of the task, and the input that the
    /// result handler needs
    async fn build_task_context(
        &self,
        claimed_task: &ClaimedTask,
        dependencies: &[crate::task::TaskNamespace],
    ) -> Result<(Context<serde_json::Value>, TaskInput), ExecutorError> {
        // CLOACINA-T-0633: delegate to the shared TaskContextBuilder so the
        // thread executor and the fleet executor resolve dependency context
        // identically (same drift-elimination pattern as TaskResultHandler).
        crate::executor::TaskContextBuilder::new(self.dal.clone())
            .with_secret_resolver(self.secret_resolver.clone())
            .with_secret_grants(self.secret_grants)
            .with_context_limits(self.config.context_limits)
            .build_with_input(claimed_task, dependencies)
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

    /// Finds the code of the task in the package version that the execution
    /// runs on (CLOACINA-T-1137, CLOACINA-T-1639).
    ///
    /// The planner pins an execution to a version at its start. An execution
    /// with no pin gets the loaded version as its pin here. Each task of the
    /// execution, and each retry, runs the code of that version. When the
    /// runtime does not have that version, the reconciler gives the task. A task from
    /// no package (macros, embedded use) has no version and gets no pin.
    async fn find_task(
        &self,
        event: &TaskReadyEvent,
        namespace: &crate::task::TaskNamespace,
    ) -> Result<Arc<dyn Task>, String> {
        let loaded = self.runtime.task_version(namespace);
        let packages = self.dal.workflow_packages();
        let pin = match (&loaded, self.reconciler.get()) {
            (Some(loaded), _) => packages
                .pin_execution_to_version(
                    event.workflow_execution_id,
                    &namespace.package_name,
                    UniversalUuid(loaded.package_id),
                    &loaded.version,
                )
                .await
                .map(Some),
            (None, Some(_)) => {
                packages
                    .get_execution_pin(event.workflow_execution_id, &namespace.package_name)
                    .await
            }
            (None, None) => Ok(None),
        }
        .map_err(|e| {
            format!(
                "Version pin of package `{}` failed: {}",
                namespace.package_name, e
            )
        })?;
        let Some(pin) = pin else {
            return self.runtime.get_task(namespace).ok_or_else(|| {
                format!(
                    "Task not found: {}: {}",
                    event.task_name,
                    self.runtime.why_not_loaded(namespace)
                )
            });
        };
        if let Some(constructor) = self
            .runtime
            .task_constructor_of_version(namespace, pin.package_id.0)
        {
            return Ok(constructor());
        }
        let reason = match (self.reconciler.get(), loaded) {
            (Some(reconciler), _) => match reconciler
                .task_of_version(pin.package_id.0, namespace)
                .await
            {
                Ok(task) => return Ok(task),
                Err(reason) => format!("the task did not load from that version: {reason}"),
            },
            (None, Some(loaded)) => format!(
                "but version {} is loaded: the task does not run on another version",
                loaded.version
            ),
            (None, None) => "but that version is not loaded".to_string(),
        };
        Err(format!(
            "Execution {} is pinned to version {} of package `{}`, {}",
            event.workflow_execution_id, pin.version, namespace.package_name, reason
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
            reconciler: self.reconciler.clone(),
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
        // read Pending the whole time. Best-effort + idempotent. The write is
        // Pending→Running only (CLOACINA-T-1633): a pause or a cancel that came
        // after the scheduler chose this task stays.
        if let Err(e) = self
            .dal
            .workflow_execution()
            .mark_running(event.workflow_execution_id)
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
            .mark_started_by(event.task_execution_id, self.claim_runner_id())
            .await
        {
            tracing::warn!(
                task_id = %event.task_execution_id,
                error = %e,
                "Failed to stamp task started_at"
            );
        }
    }

    /// Step 7: finds the task in the version of the execution, and builds the
    /// input context, in this order.
    ///
    /// Returns the task, its context and its input, or the first failure.
    async fn prepare_task(
        &self,
        event: &TaskReadyEvent,
        claimed_task: &ClaimedTask,
    ) -> Result<(Arc<dyn Task>, Context<serde_json::Value>, TaskInput), PreRunFailure> {
        // Resolve task from global registry
        let namespace = parse_namespace(&claimed_task.task_name).map_err(|e| PreRunFailure {
            reason: "validation_failed",
            message: format!("Invalid namespace: {}", e),
        })?;

        // CLOACINA-T-1137, CLOACINA-T-1639: an execution runs all its tasks on
        // the package version it started with.
        let task = self
            .find_task(event, &namespace)
            .await
            .map_err(|message| PreRunFailure {
                reason: "task_not_found",
                message,
            })?;

        // Build context for execution
        let dependencies = task.dependencies();
        let (context, input) = self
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
        Ok((task, context, input))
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

/// Step 10: stops the heartbeat, and waits for it at most 100 ms.
async fn stop_heartbeat(heartbeat_handle: Option<tokio::task::JoinHandle<()>>) {
    // COR-08: actually wait for the heartbeat task to finish so the
    // synchronous-close contract holds. Without the bounded await,
    // an in-flight `dal.task_execution().heartbeat(...)` could still
    // be racing the release of the claim. 100ms is plenty: the heartbeat loop's only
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
    /// 7. Find the task in the version of the execution, and build the input context
    ///    (`ThreadTaskExecutor::prepare_task`). If one of these fails, stop
    ///    the heartbeat, mark the task Failed
    ///    (`ThreadTaskExecutor::fail_before_run`), release the claim, and
    ///    return `Failed`.
    /// 8. Run the task in its time limit, in a race against the cancel
    ///    signal (`ThreadTaskExecutor::run_task`).
    /// 9. Give the outcome to the shared `TaskResultHandler`. It writes the
    ///    state, the retry, the output context and the counters.
    /// 10. Stop the heartbeat.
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
    /// - The heartbeat stops after step 9, as in the fleet executor. The last
    ///   state write can wait for a database connection, and the claim must
    ///   not get stale in that time (CLOACINA-T-1766).
    /// - The database writes occur in the order of the steps. Step 8 writes
    ///   `sub_status` only for a task with a handle.
    /// - A failure of a best-effort write (steps 4, 6 and 11, and the
    ///   `sub_status` writes) logs a warning. It does not stop the task.
    /// - A failure in step 7 skips steps 8 and 9. It does steps 10 and 11:
    ///   the heartbeat stops before the Failed write, and the claim release
    ///   comes after it.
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

        let (task, context, input) = match self.prepare_task(&event, &claimed_task).await {
            Ok(prepared) => prepared,
            Err(failure) => {
                // CLOACINA-T-1529: steps 10 and 11 also on this exit. Else the
                // heartbeat runs on: the Failed write keeps `claimed_by`.
                stop_heartbeat(heartbeat_handle).await;
                let result = self
                    .fail_before_run(&event, &claimed_task, failure, start)
                    .await;
                self.release_claim(&event).await;
                return Ok(result);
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

        // Delegate post-execution handling (status writes, retry decision,
        // context persistence, counters, logging) to the shared
        // `TaskResultHandler` (CLOACINA-T-0630). The fleet executor (CLOACINA-T-0633) will use
        // an analogous handler to reconcile agent-reported results so the
        // two paths share one state-write sequence by construction.
        let retry_policy = task.retry_policy();
        let result = Ok(self
            .result_handler
            .handle_outcome_of(
                Some(input),
                &event,
                &claimed_task,
                execution_result,
                &retry_policy,
                duration,
            )
            .await);

        // The heartbeat runs on until the state is written: the write can wait
        // for a database connection for longer than the stale claim threshold,
        // and a sweep would then start the task a second time (CLOACINA-T-1766).
        stop_heartbeat(heartbeat_handle).await;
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
mod tests;
