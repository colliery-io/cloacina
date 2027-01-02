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

//! The scheduler loop, which processes workflow executions.
//!
//! This module has the main scheduler loop. On each tick, the loop processes the
//! active workflow executions and manages task readiness.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::time;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::Runtime;
use crate::dal::DAL;
use crate::database::BackendType;
use crate::database::universal_types::UniversalUuid;
use crate::dispatcher::{Admission, DispatchError, Dispatcher, TaskReadyEvent};
use crate::error::ValidationError;
use crate::models::task_execution::TaskExecution;
use crate::models::workflow_execution::WorkflowExecutionRecord;

use super::state_manager::StateManager;

/// The maximum backoff interval while errors continue (30 seconds).
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// The maximum number of Ready tasks that one tick dispatches concurrently (CLOACINA-T-0745).
/// `dispatcher.dispatch()` blocks until the task COMPLETES (the fleet executor
/// waits on the result channel). Serial dispatch thus ran one task at a time,
/// and the executor never used its slots concurrently. The loop dispatches up to this
/// many at once, so the fleet fills all its slots. The tasks above the capacity of the
/// executor get `NoCapacity` (expected backpressure) and stay Ready for a later
/// tick. The value is well above the usual total capacity of a fleet.
const MAX_CONCURRENT_DISPATCH: usize = 64;

/// Dispatch one Ready task and log the outcome (CLOACINA-T-0745). The
/// postgres (spawned, concurrent) and sqlite (serial) dispatch paths share it.
/// `NoCapacity` is normal backpressure: the task stays Ready, and a later tick
/// tries it again. The function logs the other errors as warnings.
async fn dispatch_one(dispatcher: &Arc<dyn Dispatcher>, task: TaskExecution, turn: Admission) {
    let event = TaskReadyEvent::new(
        task.id,
        task.workflow_execution_id,
        task.task_name.clone(),
        task.attempt,
    )
    .with_admission(turn.clone());
    let outcome = dispatcher.dispatch(event).await;
    // The dispatch is over: whatever the executor did, the next one may go.
    turn.release();
    match outcome {
        Ok(()) => {}
        Err(DispatchError::NoCapacity(_)) => {
            debug!(
                task_id = %task.id,
                task_name = %task.task_name,
                "Dispatch deferred: executor at capacity"
            );
        }
        Err(e) => {
            warn!(
                task_id = %task.id,
                task_name = %task.task_name,
                error = %e,
                "Failed to dispatch ready task"
            );
        }
    }
}

/// The longest a dispatch waits for the one before it in the pass to decide
/// about its slot (CLOACINA-T-1045). After it the dispatch goes on: one slow
/// dispatch does not hold the rest of the pass.
const ADMISSION_WAIT: Duration = Duration::from_secs(5);

/// How often the loop reads the gauges of the tasks that wait from the database
/// (CLOACINA-T-1024). The loop ticks every `poll_interval` (100 ms by
/// default). A count on each tick adds ten queries a second.
const WAITING_GAUGE_INTERVAL: Duration = Duration::from_secs(5);

/// The number of consecutive errors before the loop logs a circuit-open warning.
const CIRCUIT_OPEN_THRESHOLD: u32 = 5;

/// The shortest time between two log lines of the same readiness error of
/// one execution (CLOACINA-T-1253). The pass runs about ten times a second. When the
/// loop logged one stuck execution on each pass, the server log became full in less than a minute.
const READINESS_ERROR_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// The readiness error that an execution had on its last pass (CLOACINA-T-1253).
#[derive(Debug)]
struct ReadinessError {
    /// The text of the error. A new text is a new error, and the loop logs it at once.
    text: String,
    /// When the loop first saw this error.
    first_at: std::time::Instant,
    /// When the loop last logged it.
    logged_at: std::time::Instant,
    /// Passes that failed with it since the last log line.
    since_logged: u64,
    /// Passes that failed with it in all.
    total: u64,
}

/// What to log for a readiness error of an execution on this pass.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReadinessLog {
    /// A new error of the execution (the first, or a new text): log it.
    New,
    /// The same error, and the interval has passed: log a reminder with the
    /// passes since the last line and the time since the first.
    Reminder { passes: u64, for_secs: u64 },
    /// The same error within the interval: count it only.
    Quiet,
}

/// The readiness errors of the executions, by execution (CLOACINA-T-1253). Also the
/// record of the executions with a missing dependency task (CLOACINA-T-1259).
#[derive(Debug, Default)]
pub(super) struct ReadinessErrors(HashMap<UniversalUuid, ReadinessError>);

impl ReadinessErrors {
    /// Record a failed readiness update of `run`, and say what to log.
    pub(super) fn failed(
        &mut self,
        run: UniversalUuid,
        text: String,
        now: std::time::Instant,
    ) -> ReadinessLog {
        match self.0.get_mut(&run) {
            Some(last) if last.text == text => {
                last.since_logged += 1;
                last.total += 1;
                if now.duration_since(last.logged_at) < READINESS_ERROR_LOG_INTERVAL {
                    return ReadinessLog::Quiet;
                }
                let passes = last.since_logged;
                last.logged_at = now;
                last.since_logged = 0;
                ReadinessLog::Reminder {
                    passes,
                    for_secs: now.duration_since(last.first_at).as_secs(),
                }
            }
            _ => {
                self.0.insert(
                    run,
                    ReadinessError {
                        text,
                        first_at: now,
                        logged_at: now,
                        since_logged: 0,
                        total: 1,
                    },
                );
                ReadinessLog::New
            }
        }
    }

    /// The update of the readiness of `run` succeeded: forget its error. Returns the
    /// number of passes that failed, when it had one.
    pub(super) fn recovered(&mut self, run: UniversalUuid) -> Option<u64> {
        self.0.remove(&run).map(|e| e.total)
    }

    /// Keep only the executions that are still active.
    fn retain_active(&mut self, active: &std::collections::HashSet<UniversalUuid>) {
        self.0.retain(|run, _| active.contains(run));
    }

    /// The number of executions whose last readiness update failed.
    fn len(&self) -> usize {
        self.0.len()
    }
}

/// Scheduler loop operations.
pub(super) struct SchedulerLoop<'a> {
    dal: &'a DAL,
    runtime: Arc<Runtime>,
    instance_id: Uuid,
    poll_interval: Duration,
    /// The optional dispatcher that pushes tasks to execution
    dispatcher: Option<Arc<dyn Dispatcher>>,
    /// Shutdown signal — when the sender drops or sends, the loop exits cleanly.
    shutdown_rx: Option<tokio::sync::watch::Receiver<bool>>,
    /// The count of consecutive errors, for the circuit breaker and the backoff.
    consecutive_errors: u32,
    /// When the loop last read the waiting-task gauges. `None` before the first
    /// read. A mutex because `process_active_executions` takes `&self`.
    waiting_gauge_read_at: std::sync::Mutex<Option<std::time::Instant>>,
    /// The pools and priorities that the loop set the waiting-task gauges for
    /// (CLOACINA-T-1027, CLOACINA-T-1123). When the last task of a series stops
    /// its wait, the loop sets the series to zero once more. Else it keeps the last value.
    waiting_gauge_pools: std::sync::Mutex<std::collections::BTreeSet<(String, u8)>>,
    /// The ageing interval of the work that waits (CLOACINA-T-1045).
    priority_aging_interval: Duration,
    /// The last turn of the ordered pass before this one, and when that pass
    /// began (CLOACINA-T-1045). While its dispatches still take their turns,
    /// a new pass dispatches nothing. The tasks of the new pass are the ones
    /// that already wait for their turn.
    ordered_pass:
        std::sync::Mutex<Option<(tokio::sync::oneshot::Receiver<()>, std::time::Instant)>>,
    /// The edges of the version that each pinned active execution runs on
    /// (CLOACINA-T-1146). The loop removes an execution when it is no longer active.
    pinned_edges: super::state_manager::PinnedEdgeCache,
    /// The readiness errors of the active executions (CLOACINA-T-1253). With them,
    /// the loop logs an execution that fails on each pass once, then at a limited rate.
    readiness_errors: std::sync::Mutex<ReadinessErrors>,
    /// The missing dependency tasks of the active executions. The loop logs them
    /// the same way (CLOACINA-T-1259).
    missing_dependencies: std::sync::Mutex<ReadinessErrors>,
}

impl<'a> SchedulerLoop<'a> {
    /// Creates a new `SchedulerLoop` with an optional dispatcher.
    pub(super) fn with_dispatcher(
        dal: &'a DAL,
        runtime: Arc<Runtime>,
        instance_id: Uuid,
        poll_interval: Duration,
        dispatcher: Option<Arc<dyn Dispatcher>>,
    ) -> Self {
        Self {
            dal,
            runtime,
            instance_id,
            poll_interval,
            dispatcher,
            shutdown_rx: None,
            consecutive_errors: 0,
            waiting_gauge_read_at: std::sync::Mutex::new(None),
            waiting_gauge_pools: std::sync::Mutex::new(std::collections::BTreeSet::new()),
            priority_aging_interval: cloacina_api_types::DEFAULT_PRIORITY_AGING_INTERVAL,
            ordered_pass: std::sync::Mutex::new(None),
            pinned_edges: std::sync::Mutex::new(HashMap::new()),
            readiness_errors: std::sync::Mutex::new(ReadinessErrors::default()),
            missing_dependencies: std::sync::Mutex::new(ReadinessErrors::default()),
        }
    }

    /// True while the dispatches of the ordered pass before this one still
    /// take their turns (CLOACINA-T-1045). A pass that began more than twice
    /// [`ADMISSION_WAIT`] ago does not count: a stuck dispatch does not stop
    /// the loop.
    fn ordered_pass_in_flight(&self) -> bool {
        let mut last = self.ordered_pass.lock().unwrap_or_else(|e| e.into_inner());
        let in_flight = match last.as_mut() {
            Some((released, began)) => {
                began.elapsed() < ADMISSION_WAIT * 2
                    && matches!(
                        released.try_recv(),
                        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                    )
            }
            None => false,
        };
        if !in_flight {
            *last = None;
        }
        in_flight
    }

    /// Set the ageing interval of the work that waits (CLOACINA-T-1045). The
    /// default is two minutes. Zero switches ageing off.
    pub(super) fn with_priority_aging_interval(mut self, interval: Duration) -> Self {
        self.priority_aging_interval = interval;
        self
    }

    /// Set the shutdown receiver for graceful termination.
    pub(super) fn with_shutdown(mut self, shutdown_rx: tokio::sync::watch::Receiver<bool>) -> Self {
        self.shutdown_rx = Some(shutdown_rx);
        self
    }

    /// Runs the main scheduler loop, which processes the active workflow executions on each tick.
    ///
    /// On each tick, this loop:
    /// 1. Finds the active workflow executions
    /// 2. Updates task readiness from the dependencies and trigger rules
    /// 3. Marks the completed workflow executions
    /// 4. Dispatches the Ready tasks, when it has a dispatcher
    /// 5. Waits for the next tick at the configured poll interval
    // Cognitive complexity 64 (limit 25), 15 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn run(&mut self) -> Result<(), ValidationError> {
        info!(
            "Starting task scheduler loop (instance: {}, poll_interval: {:?})",
            self.instance_id, self.poll_interval
        );
        let mut interval = time::interval(self.poll_interval);

        loop {
            if let Some(ref mut shutdown_rx) = self.shutdown_rx {
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = shutdown_rx.changed() => {
                        info!("SchedulerLoop shutting down");
                        break;
                    }
                }
            } else {
                interval.tick().await;
            }

            match self.process_active_executions().await {
                Ok(_) => {
                    if self.consecutive_errors > 0 {
                        info!(
                            "Scheduler loop recovered after {} consecutive errors",
                            self.consecutive_errors
                        );
                        self.consecutive_errors = 0;
                    }
                    debug!("Scheduling loop completed successfully");
                }
                Err(e) => {
                    self.consecutive_errors += 1;

                    if self.consecutive_errors == CIRCUIT_OPEN_THRESHOLD {
                        warn!(
                            "Scheduler loop circuit open: {} consecutive errors — backing off (latest: {})",
                            self.consecutive_errors, e
                        );
                    } else if self.consecutive_errors.is_multiple_of(10) {
                        // Rate-limited logging: every 10th error after circuit opens
                        warn!(
                            "Scheduler loop still failing: {} consecutive errors (latest: {})",
                            self.consecutive_errors, e
                        );
                    } else if self.consecutive_errors < CIRCUIT_OPEN_THRESHOLD {
                        error!("Scheduling loop error: {}", e);
                    }

                    // Exponential backoff: poll_interval * 2^min(errors, 8) capped at MAX_BACKOFF
                    let backoff_exp = self.consecutive_errors.min(8);
                    let backoff = self
                        .poll_interval
                        .saturating_mul(1u32 << backoff_exp)
                        .min(MAX_BACKOFF);
                    if backoff > self.poll_interval {
                        time::sleep(backoff - self.poll_interval).await;
                    }
                }
            }
        }

        Ok(())
    }

    /// Set `cloacina_waiting_tasks` and
    /// `cloacina_oldest_waiting_task_age_seconds` from the database, at most
    /// once per [`WAITING_GAUGE_INTERVAL`] (CLOACINA-T-1024). If a query fails,
    /// the gauges keep their last value.
    async fn refresh_waiting_task_gauges(&self) {
        {
            let mut read_at = self
                .waiting_gauge_read_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if read_at.is_some_and(|at| at.elapsed() < WAITING_GAUGE_INTERVAL) {
                return;
            }
            *read_at = Some(std::time::Instant::now());
        }
        // CLOACINA-T-1027: one series per pool. CLOACINA-T-1123: and per
        // workflow priority as stored on the task rows (0 to 10, so at most
        // 11 values). The pool `default` at the default priority always has
        // a series, so a tenant with no pools and no priorities reads as
        // before with `pool="default"` and `priority="5"`. A series seen once
        // is set to 0 when its last task leaves.
        match self
            .dal
            .task_execution()
            .waiting_task_stats_by_pool_and_priority()
            .await
        {
            Ok(stats) => {
                let tenant = self.dal.tenant_label().to_string();
                let now = chrono::Utc::now();
                let mut series = self
                    .waiting_gauge_pools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                series.insert((
                    cloacina_api_types::DEFAULT_AGENT_POOL.to_string(),
                    cloacina_api_types::DEFAULT_PRIORITY,
                ));
                series.extend(stats.iter().map(|g| (g.pool.clone(), g.priority)));
                for (pool, priority) in series.iter() {
                    let (count, age) = stats
                        .iter()
                        .find(|g| &g.pool == pool && g.priority == *priority)
                        .map(|g| (g.waiting.count as f64, g.waiting.oldest_age_seconds(now)))
                        .unwrap_or((0.0, 0.0));
                    metrics::gauge!(
                        "cloacina_waiting_tasks",
                        "tenant" => tenant.clone(),
                        "pool" => pool.clone(),
                        "priority" => priority.to_string()
                    )
                    .set(count);
                    metrics::gauge!(
                        "cloacina_oldest_waiting_task_age_seconds",
                        "tenant" => tenant.clone(),
                        "pool" => pool.clone(),
                        "priority" => priority.to_string()
                    )
                    .set(age);
                }
            }
            Err(e) => {
                warn!("failed to read waiting tasks for gauges: {}", e);
            }
        }
    }

    /// Processes all active workflow executions to update task readiness.
    pub(super) async fn process_active_executions(&self) -> Result<(), ValidationError> {
        let active_executions = self
            .dal
            .workflow_execution()
            .get_active_executions()
            .await?;

        // SQL-derived gauges — re-seeded every tick so they cannot drift on
        // crash, claim loss, or any path that skips
        // finalize_workflow_execution (workflows) /
        // `ThreadTaskExecutor::execute_task` (tasks). See CLOACINA-T-0534 + CLOACINA-T-0589.
        // The `tenant` label keeps the runners of one process apart: a server
        // runs one per tenant schema (CLOACINA-T-1036).
        let tenant = self.dal.tenant_label().to_string();
        metrics::gauge!("cloacina_active_workflows", "tenant" => tenant.clone())
            .set(active_executions.len() as f64);
        match self.dal.task_execution().count_running_tasks().await {
            Ok(n) => {
                metrics::gauge!("cloacina_active_tasks", "tenant" => tenant).set(n as f64);
            }
            Err(e) => {
                // Best-effort — leave the previous tick's value rather than
                // zeroing the gauge on a transient DB hiccup.
                warn!("failed to count running tasks for gauge re-seed: {}", e);
            }
        }
        self.refresh_waiting_task_gauges().await;

        if active_executions.is_empty() {
            // CLOACINA-T-1253: no active run, so none fails its readiness.
            self.readiness_errors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain_active(&std::collections::HashSet::new());
            self.missing_dependencies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain_active(&std::collections::HashSet::new());
            metrics::gauge!(
                "cloacina_scheduler_runs_failing_readiness",
                "tenant" => self.dal.tenant_label().to_string()
            )
            .set(0.0);
            // Even with no active workflow executions, dispatch any Ready tasks (e.g., retries)
            if self.dispatcher.is_some() {
                self.dispatch_ready_tasks().await?;
            }
            return Ok(());
        }

        // Batch process all active workflow executions (evaluates pending tasks, marks them Ready)
        self.process_executions_batch(active_executions).await?;

        // Dispatch all Ready tasks (including newly marked and retry tasks)
        if self.dispatcher.is_some() {
            self.dispatch_ready_tasks().await?;
        }

        Ok(())
    }

    /// Processes many workflow executions in one batch, for better performance.
    ///
    /// This method makes the work faster:
    /// 1. It loads the pending tasks of all workflow executions in one query.
    /// 2. It puts the tasks into groups by workflow execution.
    /// 3. It loads the task statuses of all workflow executions in one query.
    /// 4. It checks completion only for an execution with no pending task.
    async fn process_executions_batch(
        &self,
        active_executions: Vec<WorkflowExecutionRecord>,
    ) -> Result<(), ValidationError> {
        let execution_ids: Vec<UniversalUuid> = active_executions.iter().map(|e| e.id).collect();

        // Batch load all pending tasks across all active workflow executions
        let all_pending_tasks = self
            .dal
            .task_execution()
            .get_pending_tasks_batch(execution_ids.clone())
            .await?;

        // Group tasks by workflow execution ID for processing
        let mut tasks_by_execution: HashMap<UniversalUuid, Vec<TaskExecution>> = HashMap::new();
        for task in all_pending_tasks {
            tasks_by_execution
                .entry(task.workflow_execution_id)
                .or_default()
                .push(task);
        }

        // CLOACINA-T-0745: one query for the full task-status map per execution.
        // Dependency gating + status-based trigger conditions resolve from this
        // in memory, replacing the previous per-task `get_by_id` + per-task
        // status queries that made each tick O(executions × pending_tasks).
        let status_by_execution = self
            .dal
            .task_execution()
            .get_all_task_statuses_for_executions(execution_ids)
            .await?;
        let empty_statuses: HashMap<String, String> = HashMap::new();

        // CLOACINA-T-1146: the pinned edges of executions that ended go.
        let active: std::collections::HashSet<UniversalUuid> =
            active_executions.iter().map(|e| e.id).collect();
        self.pinned_edges
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id, _| active.contains(id));
        // CLOACINA-T-1253: and so do their readiness errors.
        self.readiness_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain_active(&active);
        // CLOACINA-T-1259: and their missing dependency tasks.
        self.missing_dependencies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain_active(&active);
        let state_manager = StateManager::new(self.dal, self.runtime.clone())
            .with_edge_cache(&self.pinned_edges)
            .with_missing_dependency_log(&self.missing_dependencies);

        // Process each workflow execution's tasks
        for execution in &active_executions {
            let statuses = status_by_execution
                .get(&execution.id)
                .unwrap_or(&empty_statuses);

            match tasks_by_execution.get(&execution.id) {
                // Has pending tasks → by definition NOT complete: update task
                // readiness only, and skip the completion query entirely
                // (CLOACINA-T-0745 — this was an unconditional per-execution query).
                Some(execution_tasks) => {
                    match state_manager
                        .update_workflow_task_readiness(execution, execution_tasks, statuses)
                        .await
                    {
                        Ok(None) => self.readiness_recovered(execution.id),
                        Ok(Some(not_loaded)) => {
                            self.wait_for_code(execution, not_loaded).await;
                        }
                        Err(e) => {
                            self.readiness_failed(execution.id, e.to_string());
                        }
                    }
                }
                // No pending tasks → candidate for completion. Only here do we
                // run check_workflow_completion (its semantics are unchanged), so
                // completion queries are bounded by idle executions, not total.
                None => {
                    self.readiness_recovered(execution.id);
                    // No task waits, so none waits for a missing dependency.
                    self.missing_dependencies
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .recovered(execution.id);
                    if self
                        .dal
                        .task_execution()
                        .check_workflow_completion(execution.id)
                        .await?
                    {
                        self.complete_execution(execution).await?;
                    }
                }
            }
        }

        // CLOACINA-T-1253: how many runs fail their readiness update now.
        let failing = self
            .readiness_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        metrics::gauge!(
            "cloacina_scheduler_runs_failing_readiness",
            "tenant" => self.dal.tenant_label().to_string()
        )
        .set(failing as f64);

        Ok(())
    }

    /// This process has no code for a task of `run` that waits
    /// (CLOACINA-T-1787). It logs why, and writes it on the waiting tasks,
    /// where the API shows it. The run stays open: a process with the code can
    /// continue it. The write goes with the log lines, at most once a minute,
    /// because a process with the code clears the reason.
    async fn wait_for_code(&self, run: &WorkflowExecutionRecord, not_loaded: String) {
        let message = format!(
            "{not_loaded}; to continue the run, start the program or load the package \
             that has its tasks, or cancel the run"
        );
        if !self.readiness_failed(run.id, message.clone()) {
            return;
        }
        if let Err(e) = self
            .dal
            .task_execution()
            .wait_not_loaded(run.id, &message)
            .await
        {
            warn!(
                "The wait reason of workflow execution {} was not saved: {}",
                run.id, e
            );
        }
    }

    /// Record and log a failed readiness update of `run` (CLOACINA-T-1253).
    /// It logs a new error at once. It logs the same error at most once per
    /// [`READINESS_ERROR_LOG_INTERVAL`], with the count of passes since the last line.
    /// Returns whether it logged a line.
    fn readiness_failed(&self, run: UniversalUuid, error: String) -> bool {
        let log = self
            .readiness_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failed(run, error.clone(), std::time::Instant::now());
        match &log {
            ReadinessLog::New => error!(
                workflow_execution_id = %run,
                "Failed to update task readiness for workflow execution {}: {} \
                 (logged again at most once a minute while it repeats)",
                run, error
            ),
            ReadinessLog::Reminder { passes, for_secs } => error!(
                workflow_execution_id = %run,
                passes,
                for_secs,
                "Still failing to update task readiness for workflow execution {}: {} \
                 ({} more failed passes since the last line, failing for {} s)",
                run,
                error,
                passes,
                for_secs
            ),
            ReadinessLog::Quiet => {}
        }
        log != ReadinessLog::Quiet
    }

    /// The update of the readiness of `run` succeeded, or it has no more tasks to make
    /// ready. Forget its error, and say so if it had one (CLOACINA-T-1253).
    fn readiness_recovered(&self, run: UniversalUuid) {
        let recovered = self
            .readiness_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recovered(run);
        if let Some(passes) = recovered {
            info!(
                workflow_execution_id = %run,
                "Task readiness of workflow execution {} updated again after {} failed passes",
                run, passes
            );
        }
    }

    /// Dispatches all Ready tasks to the executor.
    ///
    /// This method finds the tasks that are Ready (new ones or retries)
    /// and dispatches them through the configured dispatcher. It dispatches a task
    /// only if its `retry_at` time has passed (or is null).
    async fn dispatch_ready_tasks(&self) -> Result<(), ValidationError> {
        let dispatcher = match &self.dispatcher {
            Some(d) => d.clone(),
            None => return Ok(()),
        };

        // CLOACINA-T-1045: the waiting set, then the tasks to dispatch in
        // this pass in their order: workflow priority, task priority, time
        // waited, with ageing. A task put off for capacity keeps its place
        // and holds back worse tasks of its pool.
        let waiting = self.dal.task_execution().get_waiting_for_dispatch().await?;
        let ready_tasks = super::priority::dispatch_order(
            waiting,
            chrono::Utc::now(),
            self.priority_aging_interval,
        );

        if ready_tasks.is_empty() {
            metrics::counter!(
                "cloacina_scheduler_claim_attempts_total",
                "outcome" => "empty",
            )
            .increment(1);
            return Ok(());
        }

        // Backend-aware dispatch (CLOACINA-T-0745).
        //
        // `dispatcher.dispatch()` blocks until the task COMPLETES (the fleet
        // executor waits on the result channel up to RESULT_WAIT_TIMEOUT).
        //
        // - **Postgres** tolerates many concurrent writers, so dispatch
        //   fire-and-forget: spawn each so the scheduler loop returns immediately
        //   and keeps marking tasks Ready / finalizing completions at full cadence
        //   regardless of how long tasks run — this is what lets the fleet
        //   saturate under load.
        // - **SQLite** is single-writer: concurrent dispatch writes (claim /
        //   mark-running / result) contend with the loop's readiness writes and
        //   surface as "database is locked". So dispatch SERIALLY (one writer at a
        //   time) — the embedded-safe original behavior. Embedded runs are
        //   single-process/low-concurrency, so the serial cost is a non-issue.
        //
        // Exactly-once holds for both: `claim_for_runner`'s atomic CAS
        // (`WHERE claimed_by IS NULL AND status = 'Ready'`; the status since
        // CLOACINA-T-1350, so a dispatch that comes after the task ended does
        // not claim it) is the guard, and `get_ready_for_retry` now
        // excludes claimed (in-flight) tasks. In the small window before a spawned
        // dispatch claims, a re-select could re-spawn it; the CAS lets one claim
        // win, the other no-ops. Spawns/serial dispatch are bounded per tick
        // (`take`); the remainder is picked up on later ticks (backpressure).
        let concurrent = match self.dal.backend() {
            #[cfg(feature = "postgres")]
            BackendType::Postgres => true,
            #[cfg(feature = "sqlite")]
            BackendType::Sqlite => false,
        };

        // CLOACINA-T-1045: the spawned dispatches run at the same time, but
        // each waits for the one before it to decide about its slot. So the
        // free slots go to the tasks in the order of the pass.
        if concurrent && self.ordered_pass_in_flight() {
            return Ok(());
        }
        let mut before: Option<tokio::sync::oneshot::Receiver<()>> = None;
        for task in ready_tasks.into_iter().take(MAX_CONCURRENT_DISPATCH) {
            let dispatcher = dispatcher.clone();
            if concurrent {
                let (turn, released) = Admission::new();
                let wait_for = before.replace(released);
                tokio::spawn(async move {
                    if let Some(wait_for) = wait_for {
                        let _ = tokio::time::timeout(ADMISSION_WAIT, wait_for).await;
                    }
                    dispatch_one(&dispatcher, task, turn).await
                });
            } else {
                dispatch_one(&dispatcher, task, Admission::none()).await;
            }
        }
        // The turn of the last dispatch of this pass: the next pass waits
        // for it.
        if let Some(last_turn) = before {
            *self.ordered_pass.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((last_turn, std::time::Instant::now()));
        }

        Ok(())
    }

    /// Completes a workflow execution: it updates the final context and marks the execution as completed.
    ///
    /// Two scheduler ticks can both see the workflow execution as complete and both
    /// try to finish it. To guard against this race, the method reads the status first.
    /// It returns early when the status is already "Completed", "Failed" or "Cancelled".
    // Cognitive complexity 38 (limit 25), 10 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn complete_execution(
        &self,
        execution: &WorkflowExecutionRecord,
    ) -> Result<(), ValidationError> {
        // Guard: only proceed if the workflow execution is still running.
        // This prevents duplicate WorkflowCompleted events when two scheduler
        // ticks race through check_workflow_completion concurrently.
        let current = self
            .dal
            .workflow_execution()
            .get_by_id(execution.id)
            .await?;
        // CLOACINA-T-1166: a cancelled run stays cancelled.
        if matches!(
            current.status.as_str(),
            "Completed" | "Failed" | "Cancelled"
        ) {
            debug!(
                "Workflow execution {} already in status '{}', skipping completion",
                execution.id, current.status
            );
            return Ok(());
        }

        // Get task summary for logging
        let all_tasks = self
            .dal
            .task_execution()
            .get_all_tasks_for_workflow(execution.id)
            .await?;
        let completed_count = all_tasks.iter().filter(|t| t.status == "Completed").count();
        let failed_count = all_tasks.iter().filter(|t| t.status == "Failed").count();
        let skipped_count = all_tasks.iter().filter(|t| t.status == "Skipped").count();

        // Update the workflow execution's final context before marking complete
        if let Err(e) = self
            .update_execution_final_context(execution.id, &all_tasks)
            .await
        {
            warn!(
                "Failed to update final context for workflow execution {}: {}",
                execution.id, e
            );
        }

        // Determine final workflow execution status based on task outcomes
        if failed_count > 0 {
            let reason = format!(
                "{} task(s) failed, {} completed, {} skipped",
                failed_count, completed_count, skipped_count
            );
            self.dal
                .workflow_execution()
                .mark_failed(execution.id, &reason)
                .await?;
            // Workflow-level failures are always downstream of task failures.
            metrics::counter!(
                "cloacina_workflows_total",
                "status" => "failed",
                "reason" => "dependency_failed",
                "workflow" => crate::metric_labels::workflow_label(
                    self.dal.tenant_label(),
                    &execution.workflow_name,
                ),
                "tenant" => self.dal.tenant_label().to_string(),
            )
            .increment(1);
            info!(
                "Workflow execution failed: {} (name: {}, {})",
                execution.id, execution.workflow_name, reason
            );
        } else {
            self.dal
                .workflow_execution()
                .mark_completed(execution.id)
                .await?;
            metrics::counter!(
                "cloacina_workflows_total",
                "status" => "completed",
                "reason" => "ok",
                "workflow" => crate::metric_labels::workflow_label(
                    self.dal.tenant_label(),
                    &execution.workflow_name,
                ),
                "tenant" => self.dal.tenant_label().to_string(),
            )
            .increment(1);
            info!(
                "Workflow execution completed: {} (name: {}, {} completed, {} skipped)",
                execution.id, execution.workflow_name, completed_count, skipped_count
            );
        }

        // Record workflow execution duration. The active-workflows gauge is
        // SQL-derived in process_active_executions and does NOT need an
        // explicit decrement here — the next tick will re-seed it from the
        // authoritative row count.
        let duration = chrono::Utc::now() - execution.started_at.0;
        if let Ok(secs) = duration.to_std() {
            metrics::histogram!("cloacina_workflow_duration_seconds").record(secs.as_secs_f64());
        }

        Ok(())
    }

    /// Updates the final context of the workflow execution when it completes.
    ///
    /// This method finds the context of the last task that made output.
    /// It sets the `context_id` of the workflow execution to that final context.
    /// Thus `WorkflowExecutionResult.final_context` returns the correct data.
    ///
    /// **Selection rule (COR-14):** the first sort is by `completed_at` (the latest
    /// wins). The second sort is by `task_name` (the largest in lexical order
    /// wins). Thus two tasks that end in the same millisecond always
    /// give the same final context across replays.
    async fn update_execution_final_context(
        &self,
        workflow_execution_id: UniversalUuid,
        all_tasks: &[TaskExecution],
    ) -> Result<(), ValidationError> {
        let mut final_context_id: Option<UniversalUuid> = None;
        let mut latest_key: Option<(chrono::DateTime<chrono::Utc>, String)> = None;

        for task in all_tasks {
            // Only consider tasks that have finished execution and might have output context
            if (task.status == "Completed" || task.status == "Skipped")
                && let Some(completed_at) = task.completed_at
            {
                // Check if this task has a context stored
                let task_namespace = crate::task::TaskNamespace::from_string(&task.task_name)
                    .map_err(|_| {
                        crate::error::ValidationError::InvalidTaskName(task.task_name.clone())
                    })?;
                if let Ok(task_metadata) = self
                    .dal
                    .task_execution_metadata()
                    .get_by_workflow_and_task(workflow_execution_id, &task_namespace)
                    .await
                    && let Some(context_id) = task_metadata.context_id
                {
                    let candidate = (completed_at.0, task.task_name.clone());
                    // Lexicographic compare on (completed_at, task_name) —
                    // deterministic tiebreaker per COR-14.
                    let should_update = match latest_key.as_ref() {
                        None => true,
                        Some(cur) => candidate > *cur,
                    };
                    if should_update {
                        final_context_id = Some(context_id);
                        latest_key = Some(candidate);
                    }
                }
            }
        }

        // Update the workflow execution's context_id if we found a final context
        if let Some(context_id) = final_context_id {
            debug!(
                "Updating workflow execution {} final context to context_id: {}",
                workflow_execution_id, context_id
            );
            self.dal
                .workflow_execution()
                .update_final_context(workflow_execution_id, context_id)
                .await?;
        } else {
            debug!(
                "No final context found for workflow execution {} - keeping initial context",
                workflow_execution_id
            );
        }

        Ok(())
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod gauge_label_tests {
    //! The gauges that the loop sets from the database carry the `tenant`
    //! label (CLOACINA-T-1024, CLOACINA-T-1036). These tests run one pass of
    //! the loop on SQLite in memory under a thread-local metrics recorder.

    use super::*;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;
    use metrics_util::MetricKind;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    /// Each gauge series of one pass as (name, sorted labels, value).
    type Gauges = Vec<(String, Vec<(String, String)>, f64)>;

    /// Run one pass of the loop over a database with one running workflow
    /// that has one `Running` task and `ready_tasks` `Ready` tasks.
    fn gauges_after_one_pass(ready_tasks: usize) -> Gauges {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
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
                let mut tasks = vec![("load".to_string(), "Running")];
                tasks.extend((0..ready_tasks).map(|n| (format!("ready_{n}"), "Ready")));
                for (task_name, status) in tasks {
                    dal.task_execution()
                        .create(NewTaskExecution {
                            workflow_execution_id: workflow_id,
                            task_name,
                            status: status.into(),
                            attempt: 1,
                            max_attempts: 3,
                            trigger_rules: r#"{"type":"Always"}"#.into(),
                            task_configuration: "{}".into(),
                        })
                        .await
                        .unwrap();
                }
                let scheduler = SchedulerLoop::with_dispatcher(
                    &dal,
                    Arc::new(Runtime::new()),
                    Uuid::new_v4(),
                    Duration::from_millis(100),
                    None,
                );
                // The gauges are set at the top of the pass. What the pass
                // does with the workflow after that is not under test.
                let _ = scheduler.process_active_executions().await;
            })
        });
        snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|(key, _, _, _)| key.kind() == MetricKind::Gauge)
            .map(|(key, _, _, value)| {
                let mut labels: Vec<(String, String)> = key
                    .key()
                    .labels()
                    .map(|l| (l.key().to_string(), l.value().to_string()))
                    .collect();
                labels.sort();
                let value = match value {
                    DebugValue::Gauge(v) => v.into_inner(),
                    other => panic!("not a gauge: {other:?}"),
                };
                (key.key().name().to_string(), labels, value)
            })
            .collect()
    }

    /// The one series of `name`, with its labels and value.
    fn series(gauges: &Gauges, name: &str) -> (Vec<(String, String)>, f64) {
        let found: Vec<_> = gauges.iter().filter(|(n, _, _)| n == name).collect();
        assert_eq!(found.len(), 1, "series of {name}: {found:?}");
        (found[0].1.clone(), found[0].2)
    }

    fn tenant_public() -> Vec<(String, String)> {
        vec![("tenant".to_string(), "public".to_string())]
    }

    #[test]
    fn active_gauges_carry_the_tenant_label() {
        let gauges = gauges_after_one_pass(0);
        assert_eq!(
            series(&gauges, "cloacina_active_workflows"),
            (tenant_public(), 1.0)
        );
        assert_eq!(
            series(&gauges, "cloacina_active_tasks"),
            (tenant_public(), 1.0)
        );
    }

    #[test]
    fn waiting_gauges_carry_the_tenant_label_and_count_ready_tasks() {
        let gauges = gauges_after_one_pass(2);
        // CLOACINA-T-1027: the waiting gauges also carry the `pool` label. A
        // task with no pool is in `default`. CLOACINA-T-1123: and the
        // `priority` label, the workflow priority of the task row.
        let default_pool = vec![
            ("pool".to_string(), "default".to_string()),
            ("priority".to_string(), "5".to_string()),
            ("tenant".to_string(), "public".to_string()),
        ];
        assert_eq!(
            series(&gauges, "cloacina_waiting_tasks"),
            (default_pool.clone(), 2.0)
        );
        let (labels, age) = series(&gauges, "cloacina_oldest_waiting_task_age_seconds");
        assert_eq!(labels, default_pool);
        assert!((0.0..60.0).contains(&age), "age was {age}");
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod readiness_error_tests {
    //! CLOACINA-T-1253: the loop can fail to update the task readiness of an execution.
    //! Then it logs the error once, then at a limited rate, not on every pass.

    use super::*;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;
    use crate::task_logs::test_support::LogCapture;
    use metrics_util::MetricKind;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    const PASSES: usize = 30;

    #[test]
    fn the_same_error_is_logged_again_once_a_minute_with_its_count() {
        let mut errors = ReadinessErrors::default();
        let run = UniversalUuid::new_v4();
        let t0 = std::time::Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        assert_eq!(errors.failed(run, "boom".into(), t0), ReadinessLog::New);
        for s in 1..60 {
            assert_eq!(
                errors.failed(run, "boom".into(), at(s)),
                ReadinessLog::Quiet
            );
        }
        assert_eq!(
            errors.failed(run, "boom".into(), at(60)),
            ReadinessLog::Reminder {
                passes: 60,
                for_secs: 60
            }
        );
        assert_eq!(
            errors.failed(run, "boom".into(), at(61)),
            ReadinessLog::Quiet
        );
        // A new error text is logged at once.
        assert_eq!(
            errors.failed(run, "other".into(), at(62)),
            ReadinessLog::New
        );
        // Another run has its own record.
        let other = UniversalUuid::new_v4();
        assert_eq!(
            errors.failed(other, "other".into(), at(62)),
            ReadinessLog::New
        );
        assert_eq!(errors.len(), 2);
        // An update that works forgets the run; the next error is new.
        assert_eq!(errors.recovered(run), Some(1));
        assert_eq!(errors.recovered(run), None);
        assert_eq!(
            errors.failed(run, "other".into(), at(63)),
            ReadinessLog::New
        );
        // A run that is no longer active is forgotten.
        errors.retain_active(&[other].into_iter().collect());
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn a_run_whose_readiness_fails_on_each_pass_logs_one_error_and_is_counted() {
        let capture = LogCapture::default();
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let done_status = {
            let _log = tracing::subscriber::set_default(capture.subscriber(tracing::Level::INFO));
            metrics::with_local_recorder(&recorder, || {
                rt.block_on(async move {
                    let db = crate::database::test_database().await;
                    let dal = DAL::new(db);
                    // A run with a task that waits to be made ready, of a
                    // workflow that is not loaded: each readiness update fails.
                    let stuck = dal
                        .workflow_execution()
                        .create(NewWorkflowExecution {
                            workflow_name: "not_loaded".into(),
                            workflow_version: "1.0".into(),
                            status: "Running".into(),
                            context_id: None,
                        })
                        .await
                        .unwrap()
                        .id;
                    dal.task_execution()
                        .create(NewTaskExecution {
                            workflow_execution_id: stuck,
                            task_name: "public::pkg::not_loaded::act".into(),
                            status: "NotStarted".into(),
                            attempt: 1,
                            max_attempts: 1,
                            trigger_rules: r#"{"type":"Always"}"#.into(),
                            task_configuration: "{}".into(),
                        })
                        .await
                        .unwrap();
                    // A second run whose one task ended: the pass completes it.
                    let done = dal
                        .workflow_execution()
                        .create(NewWorkflowExecution {
                            workflow_name: "done".into(),
                            workflow_version: "1.0".into(),
                            status: "Running".into(),
                            context_id: None,
                        })
                        .await
                        .unwrap()
                        .id;
                    dal.task_execution()
                        .create(NewTaskExecution {
                            workflow_execution_id: done,
                            task_name: "public::pkg::done::load".into(),
                            status: "Completed".into(),
                            attempt: 1,
                            max_attempts: 1,
                            trigger_rules: r#"{"type":"Always"}"#.into(),
                            task_configuration: "{}".into(),
                        })
                        .await
                        .unwrap();

                    let scheduler = SchedulerLoop::with_dispatcher(
                        &dal,
                        Arc::new(Runtime::new()),
                        Uuid::new_v4(),
                        Duration::from_millis(100),
                        None,
                    );
                    for _ in 0..PASSES {
                        scheduler.process_active_executions().await.unwrap();
                    }
                    dal.workflow_execution()
                        .get_by_id(done)
                        .await
                        .unwrap()
                        .status
                })
            })
        };

        assert_eq!(done_status, "Completed", "the other run goes on");

        let text = capture.text();
        let errors: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("ERROR") && line.contains("task readiness"))
            .collect();
        assert_eq!(
            errors.len(),
            1,
            "one error line in {PASSES} passes, not one per pass:\n{text}"
        );
        assert!(
            errors[0].contains("not_loaded"),
            "the first line has the error: {}",
            errors[0]
        );

        let failing: Vec<f64> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|(key, _, _, _)| {
                key.kind() == MetricKind::Gauge
                    && key.key().name() == "cloacina_scheduler_runs_failing_readiness"
            })
            .map(|(_, _, _, value)| match value {
                DebugValue::Gauge(v) => v.into_inner(),
                other => panic!("not a gauge: {other:?}"),
            })
            .collect();
        assert_eq!(failing, vec![1.0], "one run fails its readiness update");
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod missing_dependency_tests {
    //! CLOACINA-T-1259: an execution can have a task that depends on a task with no row
    //! in the execution. The loop warns once, then at most once a minute with a count,
    //! not on every pass.

    use super::*;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;
    use crate::task::TaskNamespace;
    use crate::task_logs::test_support::LogCapture;
    use crate::{Context, Task, TaskError};
    use async_trait::async_trait;

    const PASSES: usize = 30;
    const PACKAGE: &str = "dep_pkg";
    const WORKFLOW: &str = "dep_wf";

    fn ns(task: &str) -> TaskNamespace {
        TaskNamespace::new("public", PACKAGE, WORKFLOW, task)
    }

    struct DepTask {
        id: String,
        deps: Vec<TaskNamespace>,
    }

    #[async_trait]
    impl Task for DepTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            Ok(context)
        }
        fn id(&self) -> &str {
            &self.id
        }
        fn dependencies(&self) -> &[TaskNamespace] {
            &self.deps
        }
    }

    /// A runtime with the workflow `act` depends on `plan`.
    fn loaded() -> Arc<Runtime> {
        loaded_as(PACKAGE)
    }

    /// The same workflow of `package`.
    fn loaded_as(package: &str) -> Arc<Runtime> {
        let ns = |task: &str| TaskNamespace::new("public", package, WORKFLOW, task);
        let runtime = Arc::new(Runtime::empty());
        let mut workflow = crate::workflow::Workflow::new(WORKFLOW);
        workflow.set_package(package);
        workflow
            .add_task(Arc::new(DepTask {
                id: "plan".into(),
                deps: vec![],
            }))
            .unwrap();
        workflow
            .add_task(Arc::new(DepTask {
                id: "act".into(),
                deps: vec![ns("plan")],
            }))
            .unwrap();
        runtime.register_workflow(WORKFLOW.to_string(), move || workflow.clone());
        runtime
    }

    /// The lines of `text` that warn of the missing dependency.
    fn warnings(text: &str) -> Vec<&str> {
        text.lines()
            .filter(|line| line.contains("WARN") && line.contains("Dependency task"))
            .collect()
    }

    #[test]
    fn a_run_with_a_missing_dependency_task_warns_once_in_30_passes() {
        let capture = LogCapture::default();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let seen = capture.clone();
        let status = {
            let _log = tracing::subscriber::set_default(capture.subscriber(tracing::Level::INFO));
            rt.block_on(async move {
                let db = crate::database::test_database().await;
                let dal = DAL::new(db);
                // A run with a row for `act` and none for `plan`, its
                // dependency.
                let run = dal
                    .workflow_execution()
                    .create(NewWorkflowExecution {
                        workflow_name: WORKFLOW.into(),
                        workflow_version: "1.0".into(),
                        status: "Running".into(),
                        context_id: None,
                    })
                    .await
                    .unwrap()
                    .id;
                let act = dal
                    .task_execution()
                    .create(NewTaskExecution {
                        workflow_execution_id: run,
                        task_name: ns("act").to_string(),
                        status: "NotStarted".into(),
                        attempt: 1,
                        max_attempts: 1,
                        trigger_rules: r#"{"type":"Always"}"#.into(),
                        task_configuration: "{}".into(),
                    })
                    .await
                    .unwrap()
                    .id;

                let scheduler = SchedulerLoop::with_dispatcher(
                    &dal,
                    loaded(),
                    Uuid::new_v4(),
                    Duration::from_millis(100),
                    None,
                );
                for _ in 0..PASSES {
                    scheduler.process_active_executions().await.unwrap();
                }
                let after_passes = warnings(&seen.text()).len();

                // A minute after the last line, the next pass logs the
                // warning again with the passes since.
                {
                    let mut record = scheduler
                        .missing_dependencies
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let entry = record.0.get_mut(&run).expect("the run is recorded");
                    entry.logged_at -= READINESS_ERROR_LOG_INTERVAL;
                }
                scheduler.process_active_executions().await.unwrap();
                let status = dal.task_execution().get_by_id(act).await.unwrap().status;
                (after_passes, status)
            })
        };
        let (after_passes, status) = status;

        assert_eq!(status, "NotStarted", "the task still waits, as before");
        let text = capture.text();
        let lines = warnings(&text);
        assert_eq!(
            after_passes, 1,
            "one warning in {PASSES} passes, not one per pass:\n{text}"
        );
        assert!(
            lines[0].contains(&ns("plan").to_string()) && lines[0].contains(&ns("act").to_string()),
            "the line names the dependency and the task: {}",
            lines[0]
        );
        assert_eq!(lines.len(), 2, "one more line after a minute:\n{text}");
        assert!(
            lines[1].contains(&format!("{PASSES} more passes")),
            "the line after a minute has the count of passes since: {}",
            lines[1]
        );
    }

    /// CLOACINA-T-1787: a process with the workflow of another crate name says
    /// why the run waits. A process with the code of the run clears the reason
    /// and continues the run.
    #[tokio::test]
    async fn a_task_that_is_not_loaded_gets_a_reason_until_its_code_is_back() {
        let dal = DAL::new(crate::database::test_database().await);
        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: WORKFLOW.into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        let mut ids = Vec::new();
        for (task, status) in [("plan", "Running"), ("act", "NotStarted")] {
            let row = NewTaskExecution {
                workflow_execution_id: run,
                task_name: ns(task).to_string(),
                status: status.into(),
                attempt: 1,
                max_attempts: 1,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            };
            ids.push(dal.task_execution().create(row).await.unwrap().id);
        }
        let (plan, act) = (ids[0], ids[1]);
        let pass_with = async |runtime: Arc<Runtime>| {
            let interval = Duration::from_millis(100);
            SchedulerLoop::with_dispatcher(&dal, runtime, Uuid::new_v4(), interval, None)
                .process_active_executions()
                .await
                .unwrap();
            let row = dal.task_execution().get_by_id(act).await.unwrap();
            (row.status, row.wait_message.unwrap_or_default())
        };

        let (status, why) = pass_with(loaded_as("new_name")).await;
        assert_eq!(status, "NotStarted");
        assert!(why.contains("`new_name`, not of `dep_pkg`"), "{why}");
        let (_, why) = pass_with(Arc::new(Runtime::empty())).await;
        assert!(why.contains("no workflow `dep_wf` is loaded"), "{why}");

        // `act` still waits for `plan`, and has no other reason.
        let waits = ("NotStarted".to_string(), String::new());
        assert_eq!(pass_with(loaded()).await, waits);
        pass_with(loaded_as("new_name")).await;
        let tasks = dal.task_execution();
        assert!(tasks.mark_completed(plan, None).await.unwrap());
        assert_eq!(
            pass_with(loaded()).await,
            ("Ready".to_string(), String::new())
        );
    }

    /// A state manager without the record of the loop still warns on each call,
    /// as before.
    #[test]
    fn a_state_manager_without_the_record_warns_each_time() {
        let capture = LogCapture::default();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        {
            let _log = tracing::subscriber::set_default(capture.subscriber(tracing::Level::INFO));
            rt.block_on(async move {
                let db = crate::database::test_database().await;
                let dal = DAL::new(db);
                let run = dal
                    .workflow_execution()
                    .create(NewWorkflowExecution {
                        workflow_name: WORKFLOW.into(),
                        workflow_version: "1.0".into(),
                        status: "Running".into(),
                        context_id: None,
                    })
                    .await
                    .unwrap();
                let act = dal
                    .task_execution()
                    .create(NewTaskExecution {
                        workflow_execution_id: run.id,
                        task_name: ns("act").to_string(),
                        status: "NotStarted".into(),
                        attempt: 1,
                        max_attempts: 1,
                        trigger_rules: r#"{"type":"Always"}"#.into(),
                        task_configuration: "{}".into(),
                    })
                    .await
                    .unwrap();
                let manager = StateManager::new(&dal, loaded());
                for _ in 0..2 {
                    manager
                        .update_workflow_task_readiness(
                            &run,
                            std::slice::from_ref(&act),
                            &HashMap::new(),
                        )
                        .await
                        .unwrap();
                }
            });
        }
        assert_eq!(warnings(&capture.text()).len(), 2);
    }

    /// CLOACINA-T-1366: two replicas read the same waiting task in their
    /// readiness passes. The first marks it Ready, dispatches it, and it
    /// completes. The second pass, from its older read, then marks it Ready
    /// again. The task must stay Completed. Else a runner claims the Ready task, its
    /// body runs a second time, and the execution ends without its context.
    #[test]
    fn a_late_readiness_pass_does_not_make_a_completed_task_ready_again() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let db = crate::database::test_database().await;
            let dal = DAL::new(db);
            let run = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: WORKFLOW.into(),
                    workflow_version: "1.0".into(),
                    status: "Running".into(),
                    context_id: None,
                })
                .await
                .unwrap();
            for (task, status) in [("plan", "Completed"), ("act", "NotStarted")] {
                dal.task_execution()
                    .create(NewTaskExecution {
                        workflow_execution_id: run.id,
                        task_name: ns(task).to_string(),
                        status: status.into(),
                        attempt: 1,
                        max_attempts: 1,
                        trigger_rules: r#"{"type":"Always"}"#.into(),
                        task_configuration: "{}".into(),
                    })
                    .await
                    .unwrap();
            }
            // Both replicas read the waiting task and the statuses now.
            let read = dal
                .task_execution()
                .get_pending_tasks_batch(vec![run.id])
                .await
                .unwrap();
            assert_eq!(read.len(), 1);
            let act = read[0].id;
            let statuses: HashMap<String, String> =
                [(ns("plan").to_string(), "Completed".to_string())].into();

            // The first replica marks it Ready; its dispatch claims it, the
            // body runs and the task completes.
            let first = StateManager::new(&dal, loaded());
            first
                .update_workflow_task_readiness(&run, &read, &statuses)
                .await
                .unwrap();
            let tasks = dal.task_execution();
            let runner = UniversalUuid::new_v4();
            assert_eq!(
                tasks.claim_for_runner(act, runner).await.unwrap(),
                crate::dal::unified::task_execution::RunnerClaimResult::Claimed
            );
            tasks.mark_started(act).await.unwrap();
            assert!(tasks.mark_completed(act, Some(runner)).await.unwrap());
            assert!(tasks.release_runner_claim(act, runner).await.unwrap());

            // The second replica's pass comes now, from its older read.
            let second = StateManager::new(&dal, loaded());
            second
                .update_workflow_task_readiness(&run, &read, &statuses)
                .await
                .unwrap();

            let row = tasks.get_by_id(act).await.unwrap();
            assert_eq!(
                row.status, "Completed",
                "a late readiness pass made the completed task {} again",
                row.status
            );
            assert_ne!(
                tasks
                    .claim_for_runner(act, UniversalUuid::new_v4())
                    .await
                    .unwrap(),
                crate::dal::unified::task_execution::RunnerClaimResult::Claimed,
                "a second dispatch claims the task: its body runs again"
            );
            let marked_ready = dal
                .execution_event()
                .list_by_workflow(run.id)
                .await
                .unwrap()
                .into_iter()
                .filter(|e| e.task_execution_id == Some(act) && e.event_type == "task_marked_ready")
                .count();
            assert_eq!(marked_ready, 1, "the task is marked Ready once");
        });
    }
}
