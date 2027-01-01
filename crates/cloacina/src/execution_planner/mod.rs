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

//! # Task Scheduler
//!
//! The Task Scheduler converts Workflow definitions into execution plans that it keeps in the
//! database. It manages task readiness from the dependencies and the trigger rules.
//!
//! ## Overview
//!
//! The scheduler uses these Cloacina components:
//! - **Workflow**: the task definitions and dependency graphs
//! - **Context**: the type-safe execution context, which it can serialize
//! - **Database**: the store of the execution state
//! - **DAL**: the data access layer for database operations
//!
//! ## Key Features
//!
//! - Convert Workflow instances into execution plans in the database
//! - Manage the task state transitions from the dependencies
//! - Support advanced trigger rules for conditional execution
//! - Work with the executor through the state in the database
//! - Manage and merge the contexts of task dependencies
//!
//! The [`StaleClaimSweeper`](crate::execution_planner::stale_claim_sweeper::StaleClaimSweeper)
//! recovers orphaned tasks separately. It releases stale claims when their heartbeat
//! expires, not from the wall-clock task status.
//!
//! ## Task State Management
//!
//! Tasks go through these states:
//! - **NotStarted**: the first state, when the planner creates the task
//! - **Pending**: the task waits for its dependencies to complete
//! - **Ready**: the dependencies are met, and the task can execute
//! - **Running**: the task executes now
//! - **Completed**: the task finished successfully
//! - **Failed**: the execution failed. After the last recovery attempt, the sweeper
//!   sets Failed with an `ABANDONED:` error. Abandoned is not a separate state.
//! - **Skipped**: the trigger rules skipped the task
//!
//! ## Error Handling & Recovery
//!
//! The scheduler uses the retry policy of each task to handle failures.
//! An orphaned task has a claim by a runner whose heartbeat has expired.
//! The stale claim sweeper reclaims orphaned tasks, not the scheduler startup.
//!
//! ## Context Management
//!
//! The scheduler handles contexts with these rules:
//! - The workflow execution gives the first context.
//! - A task with one dependency gets the context of that dependency.
//! - A task with more dependencies gets their merged contexts. A later one overrides an earlier one.
//! - Serialization and deserialization are type-safe.
//! - Trigger rules can check context values.
//!
//! ## Performance Considerations
//!
//! - The scheduler loop runs every 100 ms by default (the poll interval).
//! - Efficient database queries update the task states.
//! - The loop checks task readiness in batches.
//! - The merge of the contexts of many dependencies is fast.
//! - Concurrent operations lock the database as little as possible.
//!
//! ## Thread Safety
//!
//! The scheduler can operate concurrently:
//! - Database operations are thread-safe.
//! - Task state transitions are atomic.
//! - The context merge is safe for parallel tasks.
//! - Trigger rule evaluation takes no locks.
//!
//! ## Usage
//!
//! ```rust,ignore
//! use cloacina::{workflow, task, Context, Database, TaskError};
//! use cloacina::execution_planner::TaskScheduler;
//!
//! // Define tasks
//! #[task(id = "fetch-data", dependencies = [])]
//! async fn fetch_data(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
//!     context.insert("data", serde_json::json!({"status": "fetched"}))?;
//!     Ok(())
//! }
//!
//! // Create workflow
//! let workflow = workflow! {
//!     name: "data-pipeline",
//!     description: "Simple data processing workflow",
//!     tasks: [fetch_data]
//! };
//!
//! // Schedule execution
//! let database = Database::new("postgresql://localhost/cloacina")?;
//! let scheduler = TaskScheduler::new(database, vec![workflow]);
//! let input_context = Context::new();
//! let execution_id = scheduler.schedule_workflow_execution("data-pipeline", input_context).await?;
//!
//! // Run scheduling loop
//! scheduler.run_scheduling_loop().await?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod context_manager;
pub mod priority;
mod scheduler_loop;
pub mod stale_claim_sweeper;
mod state_manager;
mod trigger_rules;

// Re-export public types
pub use priority::{PriorityAuthority, PriorityChange, RunPriority, WaitingOrder};
pub use trigger_rules::{TriggerCondition, TriggerRule, ValueOperator};

use std::sync::Arc;
use std::time::Duration;

use crate::database::WriteTransaction;
use diesel::prelude::*;
use tracing::{info, warn};
use uuid::Uuid;

use crate::Runtime;
use crate::dal::DAL;
use crate::dal::unified::models::{
    NewUnifiedDbContext, NewUnifiedTaskExecution, NewUnifiedWorkflowExecution,
    WorkflowExecutionPackagePin,
};
use crate::database::schema::unified::{
    contexts, schedules, task_executions, workflow_execution_package_pins, workflow_executions,
    workflow_packages,
};
use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};
use crate::dispatcher::Dispatcher;
use crate::error::ValidationError;
use crate::task::TaskNamespace;
use crate::trigger::CursorSave;
use crate::{Context, Database, Workflow};

use scheduler_loop::SchedulerLoop;

/// The message of the refusal of an execution that a pause holds.
const HELD_BY_PAUSE: &str =
    "a pause of the workflow or of the schedule holds the run until the resume";

/// Tells if `error` is the refusal of an execution that a pause holds
/// (CLOACINA-T-1772). The transaction wrote nothing. The same fire can start after
/// the resume.
pub(crate) fn is_held_by_pause(error: &ValidationError) -> bool {
    matches!(error, ValidationError::ExecutionFailed { message } if message == HELD_BY_PAUSE)
}

/// What a pause can hold of an execution that a person did not start.
struct PauseCheck {
    /// The package of the workflow. A pause of a workflow is on the package
    /// version in service.
    package_name: String,
    /// The schedule that fires the execution.
    schedule_id: Option<UniversalUuid>,
}

/// Reads whether a pause holds an execution, in the transaction that creates it.
/// On PostgreSQL, `for_share` makes a pause at the same time wait until the
/// execution exists, or makes this read wait for the pause.
macro_rules! pause_holds {
    ($conn:expr, $check:expr $(, $lock:ident)?) => {{
        let mut paused: Vec<UniversalBool> = match $check.schedule_id {
            Some(id) => schedules::table
                .find(id)
                .select(schedules::paused)
                $(.$lock())?
                .load($conn)?,
            None => Vec::new(),
        };
        paused.extend(
            workflow_packages::table
                .filter(workflow_packages::package_name.eq(&$check.package_name))
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .filter(workflow_packages::build_status.eq("success"))
                .select(workflow_packages::paused)
                $(.$lock())?
                .load::<UniversalBool>($conn)?,
        );
        paused.iter().any(|paused| paused.is_true())
    }};
}

/// One task row the planner writes for a new workflow execution.
struct PlannedTaskRow {
    task_name: String,
    trigger_rules: String,
    task_config: String,
    max_attempts: i32,
    /// CLOACINA-T-1027: the agent pool of the task (`None` = `default`) and its
    /// requests, from `Task::placement()`.
    pool: Option<String>,
    cpu_request_millis: Option<i64>,
    memory_request_bytes: Option<i64>,
    /// CLOACINA-T-1045: the own priority of the task, as the planner gives it.
    task_priority: i32,
    /// CLOACINA-T-1123: the priority that the task declares, as it asks; `None`
    /// when it declares none.
    task_priority_asked: Option<i32>,
}

/// The priority of an execution, as the planner calculated it (CLOACINA-T-1123).
struct ResolvedPriority {
    /// The workflow priority: what the execution asked for and what it got.
    grant: cloacina_api_types::PriorityGrant,
    /// The limit of what the code of the package declares, for the tasks.
    declared_limit: Option<u8>,
    /// The record whose last value this execution sets: kind, target, setter.
    tracked: Option<(
        &'static str,
        String,
        crate::dal::unified::priority_grants::PrioritySetter,
    )>,
}

/// The main Task Scheduler, which manages workflow executions and task readiness.
///
/// The `TaskScheduler` converts Workflow definitions into execution plans that it keeps
/// in the database. It tracks task state transitions, and manages dependencies through
/// trigger rules.
///
/// # Thread Safety
///
/// The `TaskScheduler` is thread-safe, and many threads can share it.
/// It does all database operations through a connection pool, and each state transition
/// is atomic.
///
/// # Error Handling
///
/// The scheduler handles errors as follows:
/// - It wraps database errors in `ValidationError`.
/// - It finds workflow validation errors early.
/// - It handles context evaluation errors and does not stop.
///
/// # Performance
///
/// The scheduler aims for:
/// - Efficient database operations
/// - Few locks
/// - Batch work where possible
/// - Context management that uses little memory
///
/// # Examples
///
/// ```rust,ignore
/// use cloacina::{Database, TaskScheduler};
/// use cloacina::workflow::Workflow;
///
/// // Create a new scheduler with recovery
/// let database = Database::new("postgresql://localhost/cloacina")?;
/// let scheduler = TaskScheduler::with_global_workflows_and_recovery(database).await?;
///
/// // Run the scheduling loop
/// scheduler.run_scheduling_loop().await?;
/// ```
pub struct TaskScheduler {
    dal: DAL,
    runtime: Arc<Runtime>,
    instance_id: Uuid,
    poll_interval: Duration,
    /// The optional dispatcher that pushes tasks to execution
    dispatcher: Option<Arc<dyn Dispatcher>>,
    /// Shutdown signal for graceful termination of the scheduling loop.
    shutdown_rx: Option<tokio::sync::watch::Receiver<bool>>,
    /// CLOACINA-T-1045: who limits the priority that a package declares. `None`:
    /// an execution gets a declared priority as declared.
    priority_authority: std::sync::RwLock<Option<Arc<dyn PriorityAuthority>>>,
    /// CLOACINA-T-1045: the ageing interval of the work that waits.
    priority_aging_interval: Duration,
}

impl TaskScheduler {
    /// Creates a new `TaskScheduler` with the default configuration and the global workflow registry.
    ///
    /// Use this constructor for most cases. The `TaskScheduler`:
    /// - uses all workflows in the global registry
    /// - uses the default poll interval (100ms)
    ///
    /// # Arguments
    ///
    /// * `database` - The database that keeps the state
    ///
    /// # Returns
    ///
    /// A new `TaskScheduler` that can schedule and manage workflow executions.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use cloacina::{Database, TaskScheduler};
    ///
    /// let database = Database::new("postgresql://localhost/cloacina")?;
    /// let scheduler = TaskScheduler::new(database).await?;
    /// ```
    ///
    /// # Errors
    ///
    /// May return ValidationError if construction fails.
    pub async fn new(database: Database) -> Result<Self, ValidationError> {
        let scheduler = Self::with_poll_interval(database, Duration::from_millis(100)).await?;
        Ok(scheduler)
    }

    /// Creates a new `TaskScheduler` with a custom poll interval and the global workflow registry.
    ///
    /// # Arguments
    ///
    /// * `database` - The database that keeps the state
    /// * `poll_interval` - How often to check for ready tasks
    ///
    /// # Returns
    ///
    /// A new `TaskScheduler` that can schedule and manage workflow executions.
    ///
    /// # Errors
    /// The current code returns no error.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn with_poll_interval(
        database: Database,
        poll_interval: Duration,
    ) -> Result<Self, ValidationError> {
        Ok(Self::with_poll_interval_sync(database, poll_interval))
    }

    /// Creates a new `TaskScheduler` with a custom poll interval (synchronous version).
    pub(crate) fn with_poll_interval_sync(database: Database, poll_interval: Duration) -> Self {
        let dal = DAL::new(database.clone());

        Self {
            dal,
            runtime: Arc::new(Runtime::new()),
            instance_id: Uuid::new_v4(),
            poll_interval,
            dispatcher: None,
            shutdown_rx: None,
            priority_authority: std::sync::RwLock::new(None),
            priority_aging_interval: cloacina_api_types::DEFAULT_PRIORITY_AGING_INTERVAL,
        }
    }

    /// Sets who limits the priority that a package declares
    /// (CLOACINA-T-1045). With none set, an execution gets a declared priority as
    /// declared.
    pub fn with_priority_authority(self, authority: Arc<dyn PriorityAuthority>) -> Self {
        self.set_priority_authority(authority);
        self
    }

    /// [`with_priority_authority`](Self::with_priority_authority) on a
    /// scheduler that is already built.
    pub fn set_priority_authority(&self, authority: Arc<dyn PriorityAuthority>) {
        *self
            .priority_authority
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(authority);
    }

    fn priority_authority(&self) -> Option<Arc<dyn PriorityAuthority>> {
        self.priority_authority
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Sets the ageing interval of the work that waits (CLOACINA-T-1045). For each
    /// interval that a task waited, its priority in the order improves by
    /// one. The default is two minutes. Zero switches ageing off.
    pub fn with_priority_aging_interval(mut self, interval: Duration) -> Self {
        self.priority_aging_interval = interval;
        self
    }

    /// Sets the runtime for this scheduler, replacing the default.
    pub fn with_runtime(mut self, runtime: Arc<Runtime>) -> Self {
        self.runtime = runtime;
        self
    }

    /// Returns a reference to the runtime of this scheduler.
    pub fn runtime(&self) -> &Arc<Runtime> {
        &self.runtime
    }

    /// Sets the dispatcher that pushes tasks to execution.
    ///
    /// With a dispatcher, the scheduler marks the tasks that become ready as Ready
    /// in the database, and also dispatches task events for them.
    ///
    /// # Arguments
    ///
    /// * `dispatcher` - The dispatcher to use for task events
    ///
    /// # Returns
    ///
    /// Self for method chaining
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_dispatcher(mut self, dispatcher: Arc<dyn Dispatcher>) -> Self {
        self.dispatcher = Some(dispatcher);
        self
    }

    /// Returns a reference to the dispatcher if configured.
    pub fn dispatcher(&self) -> Option<&Arc<dyn Dispatcher>> {
        self.dispatcher.as_ref()
    }

    /// Schedules a new workflow execution with the provided input context.
    ///
    /// This method:
    /// 1. Makes sure that the registry has the workflow
    /// 2. Stores the input context in the database
    /// 3. Creates a new workflow execution record
    /// 4. Creates the task execution records for all tasks of the workflow
    ///
    /// # Arguments
    ///
    /// * `workflow_name` - The name of the workflow to execute
    /// * `input_context` - The context with the input data for the workflow
    ///
    /// # Returns
    ///
    /// The UUID of the new workflow execution on success.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use cloacina::{Context, TaskScheduler};
    /// use serde_json::json;
    ///
    /// let scheduler = TaskScheduler::new(database).await?;
    /// let mut context = Context::new();
    /// context.insert("input", json!({"key": "value"}))?;
    ///
    /// let execution_id = scheduler.schedule_workflow_execution("my-workflow", context).await?;
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `ValidationError::WorkflowNotFound` if the registry does not have the workflow.
    /// Returns other validation errors if database operations fail.
    ///
    /// # Performance
    ///
    /// This operation does many database writes:
    /// - the context
    /// - the workflow execution
    /// - the task executions
    ///
    /// For consistency, it does all of them in one transaction.
    pub async fn schedule_workflow_execution(
        &self,
        workflow_name: &str,
        input_context: Context<serde_json::Value>,
    ) -> Result<Uuid, ValidationError> {
        self.schedule_workflow_execution_with_priority(
            workflow_name,
            input_context,
            RunPriority::default(),
        )
        .await
        .map(|(id, _)| id)
    }

    /// [`schedule_workflow_execution`](Self::schedule_workflow_execution)
    /// for an execution that asks for a workflow priority (CLOACINA-T-1045).
    ///
    /// Returns the execution id and the priority: what the execution asked for and
    /// what it got. It gets the priority that it asked for, under `run.limit`. An
    /// execution that asks for nothing gets what the workflow declares, under the limit
    /// of its package ([`PriorityAuthority`]).
    ///
    /// Each task row gets the priority of the workflow, and its own priority.
    /// Its own priority is what the task declares, under the same package limit.
    /// A task that declares none takes the priority of the workflow.
    ///
    /// # Errors
    /// Returns an error when
    /// [`schedule_workflow_execution_saving_cursor`](Self::schedule_workflow_execution_saving_cursor)
    /// fails.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn schedule_workflow_execution_with_priority(
        &self,
        workflow_name: &str,
        input_context: Context<serde_json::Value>,
        run: RunPriority,
    ) -> Result<(Uuid, cloacina_api_types::PriorityGrant), ValidationError> {
        self.schedule_workflow_execution_saving_cursor(workflow_name, input_context, run, None)
            .await
    }

    /// [`schedule_workflow_execution_with_priority`](Self::schedule_workflow_execution_with_priority)
    /// for an execution that a trigger fires (CLOACINA-T-1307). This method writes
    /// `cursor`, when the caller gives one, on the schedule row of the trigger. It
    /// writes it in the transaction that creates the execution. When the method does
    /// not create the execution, the old cursor stays.
    ///
    /// # Errors
    /// Returns `WorkflowNotFound` when the runtime has no workflow of this name.
    /// Returns the error of the topological sort when the workflow is not valid.
    /// Returns a `ValidationError` when a database read or write fails.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn schedule_workflow_execution_saving_cursor(
        &self,
        workflow_name: &str,
        input_context: Context<serde_json::Value>,
        run: RunPriority,
        cursor: Option<CursorSave>,
    ) -> Result<(Uuid, cloacina_api_types::PriorityGrant), ValidationError> {
        self.schedule_workflow_execution_as(
            UniversalUuid::new_v4(),
            workflow_name,
            input_context,
            run,
            cursor,
            false,
        )
        .await
    }

    /// [`schedule_workflow_execution_saving_cursor`](Self::schedule_workflow_execution_saving_cursor)
    /// with the id of the execution. It fails when an execution has this id
    /// (CLOACINA-T-1747).
    ///
    /// With `fired`, a schedule, a trigger or a reactor starts the execution, and
    /// not a person. Then a pause of the workflow or of the schedule in `run`
    /// refuses it (CLOACINA-T-1772). The read of the pause is in the transaction
    /// that creates the execution, so no execution starts after the pause.
    ///
    /// # Errors
    /// Returns the errors of `schedule_workflow_execution_saving_cursor`.
    /// Returns the error that [`is_held_by_pause`] knows when a pause refuses the
    /// execution.
    // Cognitive complexity 52 (limit 25), 17 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(crate) async fn schedule_workflow_execution_as(
        &self,
        workflow_execution_id: UniversalUuid,
        workflow_name: &str,
        input_context: Context<serde_json::Value>,
        run: RunPriority,
        cursor: Option<CursorSave>,
        fired: bool,
    ) -> Result<(Uuid, cloacina_api_types::PriorityGrant), ValidationError> {
        info!("Scheduling workflow execution: {}", workflow_name);

        // Look up workflow in scoped runtime registry
        let (workflow, package_version) = match self.runtime.workflow_with_version(workflow_name) {
            Some(found) => found,
            None => return Err(ValidationError::WorkflowNotFound(workflow_name.to_string())),
        };

        // CLOACINA-T-1192: the task rows are made from this workflow. The
        // pin to its package version is written with the rows.
        let task_ids = workflow.topological_sort()?;
        let now = UniversalTimestamp::now();
        let pins: Vec<_> = package_version
            .map(|loaded| WorkflowExecutionPackagePin {
                workflow_execution_id,
                package_name: workflow.package().to_string(),
                package_id: UniversalUuid(loaded.package_id),
                version: loaded.version,
                created_at: now,
            })
            .into_iter()
            .collect();

        let current_version = workflow.metadata().version.clone();
        let last_version = self
            .dal
            .workflow_execution()
            .get_last_version(workflow_name)
            .await?;

        if last_version.as_ref() != Some(&current_version) {
            info!(
                "Workflow '{}' version changed: {} -> {}",
                workflow_name,
                last_version.unwrap_or_else(|| "none".to_string()),
                current_version
            );
        }

        // CLOACINA-T-1788: the transaction of the run writes the context, so
        // a start that is refused leaves no context row.
        let new_context = self.dal.context().new_row(&input_context)?;

        // CLOACINA-T-1045: the priority of the run. The limit of what the
        // package's code may declare is read now, at the start of the run:
        // a limit that was raised or lowered since the publish applies.
        // CLOACINA-T-1123: the limit is the one of who published the package
        // (or created the schedule), as it is now.
        let authority = self.priority_authority();
        let resolved = self
            .resolve_run_priority(run, &workflow, workflow_name, authority.as_deref())
            .await;
        let declared_limit = resolved.declared_limit;
        let workflow_priority = resolved.grant;

        // Build all task data BEFORE the transaction
        let mut task_data: Vec<PlannedTaskRow> = Vec::with_capacity(task_ids.len());

        for task_id in &task_ids {
            let trigger_rules = self.get_task_trigger_rules(&workflow, task_id);
            let task_config = self.get_task_configuration(&workflow, task_id);
            let max_attempts = workflow
                .get_task(task_id)
                .map(|t| t.retry_policy().max_attempts)
                .unwrap_or(3);

            // CLOACINA-T-1027: the task's agent pool and requests go on its
            // row, so the fleet packs by them and the waiting gauges group
            // by pool.
            let placement = workflow
                .get_task(task_id)
                .map(|t| t.placement())
                .unwrap_or_default();

            task_data.push(PlannedTaskRow {
                task_name: task_id.to_string(),
                trigger_rules: trigger_rules.to_string(),
                task_config: task_config.to_string(),
                max_attempts,
                pool: placement.pool.clone(),
                cpu_request_millis: placement.cpu_millis().and_then(|v| i64::try_from(v).ok()),
                memory_request_bytes: placement.memory_bytes().and_then(|v| i64::try_from(v).ok()),
                task_priority: i32::from(priority::task_priority(
                    placement.priority,
                    declared_limit,
                    workflow_priority.given,
                )),
                task_priority_asked: placement.priority.map(i32::from),
            });
        }

        let pause_check = fired.then(|| PauseCheck {
            package_name: workflow.package().to_string(),
            schedule_id: run.schedule.map(UniversalUuid),
        });

        // Prepare workflow execution data
        let wf_name = workflow_name.to_string();
        let wf_version = current_version.clone();

        // Create workflow execution AND tasks in a single atomic transaction
        // This prevents the race condition where the scheduler sees a workflow execution before tasks exist
        let created = crate::dispatch_backend!(
            self.dal.backend(),
            self.create_workflow_execution_postgres(
                workflow_execution_id,
                now,
                wf_name,
                wf_version,
                new_context,
                task_data,
                workflow_priority,
                pins,
                cursor.clone(),
                pause_check,
            )
            .await,
            self.create_workflow_execution_sqlite(
                workflow_execution_id,
                now,
                wf_name,
                wf_version,
                new_context,
                task_data,
                workflow_priority,
                pins,
                cursor,
                pause_check,
            )
            .await
        );
        let unpinned = match created {
            Err(ValidationError::Database(diesel::result::Error::RollbackTransaction)) => {
                return Err(ValidationError::ExecutionFailed {
                    message: HELD_BY_PAUSE.to_string(),
                });
            }
            created => created?,
        };
        for (package, version) in unpinned {
            warn!(
                workflow = %workflow_name,
                execution = %workflow_execution_id,
                "version {version} of package `{package}` is loaded but was deleted: \
                 the execution is not pinned when it starts, its first dispatch pins it"
            );
        }

        if workflow_priority.is_held() {
            metrics::counter!(
                "cloacina_priority_held_total",
                "tenant" => self.dal.tenant_label().to_string(),
            )
            .increment(1);
            if let Some(authority) = &authority {
                authority.run_held(workflow_name, workflow_priority).await;
            }
        }

        // CLOACINA-T-1123: the given priority of a package or a schedule is
        // stored; the one run start that changes it, on any replica, reports
        // the change.
        if let (Some(authority), Some((kind, target, setter))) = (&authority, resolved.tracked) {
            match self
                .dal
                .priority_grants()
                .set_last_given(kind, &target, workflow_priority.given)
                .await
            {
                Ok(true) => {
                    authority
                        .given_changed(&priority::PriorityChange {
                            kind: kind.to_string(),
                            target,
                            workflow_name: workflow_name.to_string(),
                            setter,
                            grant: workflow_priority,
                        })
                        .await
                }
                Ok(false) => {}
                Err(e) => warn!(
                    workflow = %workflow_name,
                    "the given priority of the run was not stored: {e}"
                ),
            }
        }

        // NOTE: cloacina_active_workflows gauge is SQL-derived — re-seeded
        // each tick in SchedulerLoop::process_active_executions from the
        // workflow_executions row count. We intentionally do NOT increment
        // here; doing so would cause gauge drift on any code path that skips
        // finalize_workflow_execution (crash, claim loss, etc.).
        info!(
            priority = workflow_priority.given,
            priority_asked = workflow_priority.asked,
            "Workflow execution scheduled: {}",
            workflow_execution_id
        );
        Ok((workflow_execution_id.into(), workflow_priority))
    }

    /// The priority of an execution (CLOACINA-T-1045, CLOACINA-T-1123).
    ///
    /// - A schedule that fires the execution and has a priority: that
    ///   priority, under the limit that its creator has now.
    /// - An execution that asks for a priority: that, under `run.limit`.
    /// - Else what the workflow declares, under the limit that the publisher of
    ///   the package has now. A package with no record of its publisher (one
    ///   published before CLOACINA-T-1123) stays under
    ///   [`PriorityAuthority::declared_limit`].
    ///
    /// With no authority (the embedded use), this applies no limit and tracks
    /// nothing.
    async fn resolve_run_priority(
        &self,
        run: RunPriority,
        workflow: &Workflow,
        workflow_name: &str,
        authority: Option<&dyn PriorityAuthority>,
    ) -> ResolvedPriority {
        use crate::dal::unified::priority_grants::{KIND_PACKAGE, KIND_SCHEDULE};

        let Some(authority) = authority else {
            return ResolvedPriority {
                grant: priority::workflow_grant(run, workflow.priority(), None),
                declared_limit: None,
                tracked: None,
            };
        };
        let grants = self.dal.priority_grants();
        let read = |result: Result<
            Option<crate::dal::unified::priority_grants::PriorityGrantRow>,
            ValidationError,
        >| {
            result.unwrap_or_else(|e| {
                warn!(workflow = %workflow_name, "the record of who set the priority was not read: {e}");
                None
            })
        };

        // The package: the limit of its publisher, else the old default.
        let package = workflow.package().to_string();
        let package_row = if package.is_empty() {
            None
        } else {
            read(grants.get(KIND_PACKAGE, &package).await)
        };
        let declared_limit = match &package_row {
            Some(row) => authority.limit_of(&row.setter()).await,
            None => authority.declared_limit(workflow_name).await,
        };

        // A schedule created with a priority.
        if let Some(schedule) = run.schedule {
            let target = schedule.to_string();
            if let Some(row) = read(grants.get(KIND_SCHEDULE, &target).await)
                && let Some(asked) = row.asked()
            {
                let limit = authority.limit_of(&row.setter()).await;
                return ResolvedPriority {
                    grant: priority::grant_under(asked, limit),
                    declared_limit,
                    tracked: Some((KIND_SCHEDULE, target, row.setter())),
                };
            }
        }

        if run.asked.is_some() {
            return ResolvedPriority {
                grant: priority::workflow_grant(run, workflow.priority(), declared_limit),
                declared_limit,
                tracked: None,
            };
        }
        ResolvedPriority {
            grant: priority::workflow_grant(run, workflow.priority(), declared_limit),
            declared_limit,
            tracked: package_row.map(|row| (KIND_PACKAGE, package, row.setter())),
        }
    }

    /// Creates workflow execution and tasks in PostgreSQL.
    #[cfg(feature = "postgres")]
    // The columns of one insert; the SQLite twin takes the same list.
    #[allow(clippy::too_many_arguments)]
    async fn create_workflow_execution_postgres(
        &self,
        workflow_execution_id: UniversalUuid,
        now: UniversalTimestamp,
        workflow_name: String,
        workflow_version: String,
        new_context: Option<NewUnifiedDbContext>,
        task_data: Vec<PlannedTaskRow>,
        workflow_priority: cloacina_api_types::PriorityGrant,
        pins: Vec<WorkflowExecutionPackagePin>,
        cursor: Option<CursorSave>,
        pause_check: Option<PauseCheck>,
    ) -> Result<Vec<(String, String)>, ValidationError> {
        let conn = self
            .dal
            .database()
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

        let unpinned = conn
            .interact(move |conn| {
                conn.write_transaction(|conn| {
                    // CLOACINA-T-1307: the trigger's cursor, with the run.
                    if let Some(save) = cursor {
                        diesel::update(schedules::table.find(save.schedule_id))
                            .set(schedules::trigger_cursor.eq(save.cursor))
                            .execute(conn)?;
                    }

                    if let Some(check) = pause_check
                        && pause_holds!(conn, check, for_share)
                    {
                        return Err(diesel::result::Error::RollbackTransaction);
                    }

                    if let Some(row) = &new_context {
                        diesel::insert_into(contexts::table)
                            .values(row)
                            .execute(conn)?;
                    }

                    // Insert workflow execution
                    diesel::insert_into(workflow_executions::table)
                        .values(&NewUnifiedWorkflowExecution {
                            id: workflow_execution_id,
                            workflow_name,
                            workflow_version,
                            status: "Pending".to_string(),
                            context_id: new_context.as_ref().map(|row| row.id),
                            started_at: now,
                            created_at: now,
                            updated_at: now,
                            priority_asked: Some(i32::from(workflow_priority.asked)),
                            priority: Some(i32::from(workflow_priority.given)),
                        })
                        .execute(conn)?;

                    // Insert all tasks
                    for task in task_data {
                        diesel::insert_into(task_executions::table)
                            .values(&NewUnifiedTaskExecution {
                                id: UniversalUuid::new_v4(),
                                workflow_execution_id,
                                task_name: task.task_name,
                                status: "NotStarted".to_string(),
                                attempt: 1,
                                max_attempts: task.max_attempts,
                                trigger_rules: task.trigger_rules,
                                task_configuration: task.task_config,
                                pool: task.pool,
                                cpu_request_millis: task.cpu_request_millis,
                                memory_request_bytes: task.memory_request_bytes,
                                created_at: now,
                                updated_at: now,
                                workflow_priority: Some(i32::from(workflow_priority.given)),
                                task_priority: Some(task.task_priority),
                                task_priority_asked: task.task_priority_asked,
                            })
                            .execute(conn)?;
                    }

                    // CLOACINA-T-1192: the version pins, with a share lock on
                    // each pinned version's row (CLOACINA-T-1130), so a delete
                    // of that version cannot pass its in-use check unseen. A
                    // version row that is gone writes no pin.
                    #[derive(diesel::QueryableByName)]
                    struct Found {
                        #[diesel(sql_type = diesel::sql_types::BigInt)]
                        n: i64,
                    }
                    let mut unpinned = Vec::new();
                    for pin in pins {
                        let present = diesel::sql_query(
                            "SELECT COUNT(*) AS n FROM (SELECT id FROM workflow_packages \
                         WHERE package_name = $1 AND version = $2 FOR SHARE) AS locked",
                        )
                        .bind::<diesel::sql_types::Text, _>(&pin.package_name)
                        .bind::<diesel::sql_types::Text, _>(&pin.version)
                        .get_result::<Found>(conn)?
                        .n > 0;
                        if !present {
                            unpinned.push((pin.package_name, pin.version));
                            continue;
                        }
                        diesel::insert_into(workflow_execution_package_pins::table)
                            .values(&pin)
                            .on_conflict_do_nothing()
                            .execute(conn)?;
                    }

                    Ok::<_, diesel::result::Error>(unpinned)
                })
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

        Ok(unpinned)
    }

    /// Creates workflow execution and tasks in SQLite.
    #[cfg(feature = "sqlite")]
    // The columns of one insert; the PostgreSQL twin takes the same list.
    #[allow(clippy::too_many_arguments)]
    async fn create_workflow_execution_sqlite(
        &self,
        workflow_execution_id: UniversalUuid,
        now: UniversalTimestamp,
        workflow_name: String,
        workflow_version: String,
        new_context: Option<NewUnifiedDbContext>,
        task_data: Vec<PlannedTaskRow>,
        workflow_priority: cloacina_api_types::PriorityGrant,
        pins: Vec<WorkflowExecutionPackagePin>,
        cursor: Option<CursorSave>,
        pause_check: Option<PauseCheck>,
    ) -> Result<Vec<(String, String)>, ValidationError> {
        let conn = self
            .dal
            .database()
            .get_sqlite_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

        conn.interact(move |conn| {
            conn.write_transaction(|conn| {
                // CLOACINA-T-1307: the trigger's cursor, with the run.
                if let Some(save) = cursor {
                    diesel::update(schedules::table.find(save.schedule_id))
                        .set(schedules::trigger_cursor.eq(save.cursor))
                        .execute(conn)?;
                }

                if let Some(check) = pause_check
                    && pause_holds!(conn, check)
                {
                    return Err(diesel::result::Error::RollbackTransaction);
                }

                if let Some(row) = &new_context {
                    diesel::insert_into(contexts::table)
                        .values(row)
                        .execute(conn)?;
                }

                // Insert workflow execution
                diesel::insert_into(workflow_executions::table)
                    .values(&NewUnifiedWorkflowExecution {
                        id: workflow_execution_id,
                        workflow_name,
                        workflow_version,
                        status: "Pending".to_string(),
                        context_id: new_context.as_ref().map(|row| row.id),
                        started_at: now,
                        created_at: now,
                        updated_at: now,
                        priority_asked: Some(i32::from(workflow_priority.asked)),
                        priority: Some(i32::from(workflow_priority.given)),
                    })
                    .execute(conn)?;

                // Insert all tasks
                for task in task_data {
                    diesel::insert_into(task_executions::table)
                        .values(&NewUnifiedTaskExecution {
                            id: UniversalUuid::new_v4(),
                            workflow_execution_id,
                            task_name: task.task_name,
                            status: "NotStarted".to_string(),
                            attempt: 1,
                            max_attempts: task.max_attempts,
                            trigger_rules: task.trigger_rules,
                            task_configuration: task.task_config,
                            pool: task.pool,
                            cpu_request_millis: task.cpu_request_millis,
                            memory_request_bytes: task.memory_request_bytes,
                            created_at: now,
                            updated_at: now,
                            workflow_priority: Some(i32::from(workflow_priority.given)),
                            task_priority: Some(task.task_priority),
                            task_priority_asked: task.task_priority_asked,
                        })
                        .execute(conn)?;
                }

                // CLOACINA-T-1192: the version pins. SQLite has one writer
                // at a time, so a delete cannot run inside this transaction.
                for pin in pins {
                    diesel::insert_into(workflow_execution_package_pins::table)
                        .values(&pin)
                        .on_conflict_do_nothing()
                        .execute(conn)?;
                }

                Ok::<_, diesel::result::Error>(())
            })
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

        Ok(Vec::new())
    }

    /// Runs the main scheduler loop, which processes the active workflow executions on each tick.
    ///
    /// On each tick, this loop:
    /// 1. Finds the active workflow executions
    /// 2. Updates task readiness from the dependencies and trigger rules
    /// 3. Marks the completed workflow executions
    /// 4. Dispatches the Ready tasks, when the scheduler has a dispatcher
    /// 5. Waits for the next tick at the poll interval (100 ms by default)
    ///
    /// # Returns
    ///
    /// This method runs until the shutdown signal arrives. Then it returns `Ok(())`.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use cloacina::TaskScheduler;
    ///
    /// let scheduler = TaskScheduler::with_global_workflows(database);
    /// scheduler.run_scheduling_loop().await?;
    /// ```
    ///
    /// # Errors
    ///
    /// The loop does not stop on an error of a pass. It logs the error, waits for a
    /// backoff, and tries again.
    ///
    /// # Performance
    ///
    /// The scheduler loop:
    /// - runs every 100 ms by default (the poll interval)
    /// - processes all active workflow executions in each pass
    /// - uses efficient batch queries where possible
    /// - backs off after database errors
    ///
    /// # Thread Safety
    ///
    /// Run the scheduler loop in a separate thread or task.
    /// Do not run more than one instance at the same time.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn run_scheduling_loop(&self) -> Result<(), ValidationError> {
        let mut scheduler_loop = SchedulerLoop::with_dispatcher(
            &self.dal,
            self.runtime.clone(),
            self.instance_id,
            self.poll_interval,
            self.dispatcher.clone(),
        )
        .with_priority_aging_interval(self.priority_aging_interval);
        if let Some(ref shutdown_rx) = self.shutdown_rx {
            scheduler_loop = scheduler_loop.with_shutdown(shutdown_rx.clone());
        }
        scheduler_loop.run().await
    }

    /// Gets the trigger rules of one task from the task implementation.
    fn get_task_trigger_rules(
        &self,
        workflow: &Workflow,
        task_namespace: &TaskNamespace,
    ) -> serde_json::Value {
        workflow
            .get_task(task_namespace)
            .map(|task| task.trigger_rules())
            .unwrap_or_else(|_| serde_json::json!({"type": "Always"}))
    }

    /// Gets the task configuration (now it returns an empty object).
    fn get_task_configuration(
        &self,
        _workflow: &Workflow,
        _task_namespace: &TaskNamespace,
    ) -> serde_json::Value {
        // In the future, this could include task-specific configuration
        serde_json::json!({})
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TaskScheduler {
    /// Sets the shutdown receiver for graceful termination of the scheduling loop.
    pub fn with_shutdown(mut self, shutdown_rx: tokio::sync::watch::Receiver<bool>) -> Self {
        self.shutdown_rx = Some(shutdown_rx);
        self
    }

    /// Processes all active workflow executions to update task readiness.
    ///
    /// # Errors
    /// Returns a `ValidationError` when the scheduler loop fails to process the executions.
    pub async fn process_active_executions(&self) -> Result<(), ValidationError> {
        let scheduler_loop = SchedulerLoop::with_dispatcher(
            &self.dal,
            self.runtime.clone(),
            self.instance_id,
            self.poll_interval,
            self.dispatcher.clone(),
        )
        .with_priority_aging_interval(self.priority_aging_interval);
        scheduler_loop.process_active_executions().await
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod priority_tests;

#[cfg(all(test, feature = "sqlite"))]
mod start_pin_tests {
    //! CLOACINA-T-1192: an execution gets its pin when it starts, not at its first
    //! dispatch. The pin is the package version whose workflow made its task rows.

    use super::*;
    use crate::database::test_database;
    use crate::{Task, TaskError};

    const PACKAGE: &str = "start_pin_pkg";
    const WORKFLOW: &str = "start_pin_wf";

    struct Stub {
        id: String,
    }

    #[async_trait::async_trait]
    impl Task for Stub {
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
            &[]
        }
    }

    /// A built row of the package at `version`. This row replaces the rows made
    /// before it, so it is the active version (an upload whose build ended).
    async fn built_row(dal: &DAL, version: &str) -> uuid::Uuid {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalBool;
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(workflow_packages::table)
                .set(workflow_packages::superseded.eq(UniversalBool(true)))
                .execute(conn)
        })
        .unwrap();
        let metadata = serde_json::from_value(serde_json::json!({
            "package_name": PACKAGE,
            "workflow_name": WORKFLOW,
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
        let pid = UniversalUuid(id);
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(workflow_packages::table.find(pid))
                .set(workflow_packages::build_status.eq("success"))
                .execute(conn)
        })
        .unwrap();
        id
    }

    /// A runtime with the workflow `extract`, `load`. With `loaded_from`, the
    /// workflow is of that package version, as after a load of the reconciler.
    fn runtime(loaded_from: Option<(uuid::Uuid, &str)>) -> Arc<Runtime> {
        let runtime = Arc::new(Runtime::empty());
        let mut workflow = Workflow::new(WORKFLOW);
        workflow.set_package(PACKAGE);
        for id in ["extract", "load"] {
            workflow
                .add_task(Arc::new(Stub { id: id.to_string() }))
                .unwrap();
        }
        let load = runtime.for_loads();
        load.begin_load();
        load.register_workflow(WORKFLOW.to_string(), move || workflow.clone());
        let version = loaded_from.map(|(package_id, version)| crate::runtime::LoadedTaskVersion {
            package_id,
            version: version.to_string(),
        });
        load.publish_load(load.take_load().expect("the load"), version.as_ref());
        runtime
    }

    /// An execution starts on version 1.0.0. Then an upload adds 2.0.0, and it becomes
    /// active before the first dispatch. The first dispatch runs 1.0.0, the
    /// version whose workflow made the task rows.
    #[tokio::test]
    async fn an_upload_between_the_start_and_the_first_dispatch_does_not_move_the_pin() {
        let database = test_database().await;
        let dal = DAL::new(database.clone());
        let v1 = built_row(&dal, "1.0.0").await;
        let scheduler =
            TaskScheduler::with_poll_interval_sync(database.clone(), Duration::from_millis(100))
                .with_runtime(runtime(Some((v1, "1.0.0"))));
        let execution = UniversalUuid(
            scheduler
                .schedule_workflow_execution(WORKFLOW, Context::new())
                .await
                .expect("schedule"),
        );

        let pin_at_start = dal
            .workflow_packages()
            .get_execution_pin(execution, PACKAGE)
            .await
            .unwrap()
            .map(|p| (p.package_id.0, p.version));

        let v2 = built_row(&dal, "2.0.0").await;
        assert_ne!(v1, v2);
        let first = dal
            .workflow_packages()
            .resolve_dispatch_for_execution(execution, PACKAGE, None)
            .await
            .unwrap()
            .expect("a version to dispatch");
        assert_eq!(
            (first.package_id, first.version.as_str()),
            (v1, "1.0.0"),
            "the first dispatch runs the version that made the task rows"
        );
        assert_eq!(
            pin_at_start,
            Some((v1, "1.0.0".to_string())),
            "the execution is pinned when it starts"
        );
    }

    /// CLOACINA-T-1788: a start that the database refuses leaves no context.
    #[tokio::test]
    async fn a_refused_start_leaves_no_context_row() {
        let database = test_database().await;
        let dal = DAL::new(database.clone());
        let scheduler =
            TaskScheduler::with_poll_interval_sync(database.clone(), Duration::from_millis(100))
                .with_runtime(runtime(None));
        let mut context = Context::new();
        context.insert("k", serde_json::json!("v")).unwrap();
        let run = UniversalUuid::new_v4();
        let start = async || {
            let context = context.clone_data();
            scheduler
                .schedule_workflow_execution_as(
                    run,
                    WORKFLOW,
                    context,
                    RunPriority::default(),
                    None,
                    false,
                )
                .await
        };
        start().await.expect("the first start");
        start().await.expect_err("the id is in use");
        let rows = dal
            .context()
            .list::<serde_json::Value>(10, 0)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
    }

    /// A workflow loaded from no package (embedded use) gets no pin.
    #[tokio::test]
    async fn an_execution_of_an_embedded_workflow_gets_no_pin() {
        let database = test_database().await;
        let dal = DAL::new(database.clone());
        let scheduler =
            TaskScheduler::with_poll_interval_sync(database.clone(), Duration::from_millis(100))
                .with_runtime(runtime(None));
        let execution = UniversalUuid(
            scheduler
                .schedule_workflow_execution(WORKFLOW, Context::new())
                .await
                .expect("schedule"),
        );
        let rows = dal
            .task_execution()
            .get_all_tasks_for_workflow(execution)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            dal.workflow_packages()
                .get_execution_pin(execution, PACKAGE)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod placement_row_tests {
    //! CLOACINA-T-1027: the planner writes a task's agent pool and requests
    //! on its row when it creates the rows of a workflow execution. The fleet
    //! packs by the requests, and the waiting gauges group by the pool.

    use super::*;
    use crate::{Task, TaskError};
    use cloacina_workflow::TaskPlacement;

    struct PlacedStub {
        id: String,
        placement: TaskPlacement,
    }

    #[async_trait::async_trait]
    impl Task for PlacedStub {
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
            &[]
        }
        fn placement(&self) -> TaskPlacement {
            self.placement.clone()
        }
    }

    fn stub(id: &str, placement: TaskPlacement) -> Arc<dyn Task> {
        Arc::new(PlacedStub {
            id: id.to_string(),
            placement,
        })
    }

    #[tokio::test]
    async fn the_planner_writes_the_pool_and_requests_on_the_task_rows() {
        let database = crate::database::test_database().await;

        let build = || {
            Workflow::builder("placement_rows_workflow")
                .add_task(stub(
                    "big",
                    TaskPlacement {
                        pool: Some("large".to_string()),
                        cpu: Some("500m".to_string()),
                        memory: Some("32Gi".to_string()),
                        ..Default::default()
                    },
                ))
                .expect("add big")
                .add_task(stub("plain", TaskPlacement::default()))
                .expect("add plain")
                .build()
                .expect("build")
        };
        let runtime = Arc::new(Runtime::empty());
        runtime.register_workflow("placement_rows_workflow".to_string(), build);

        let scheduler =
            TaskScheduler::with_poll_interval_sync(database.clone(), Duration::from_millis(100))
                .with_runtime(runtime);
        let execution_id = scheduler
            .schedule_workflow_execution("placement_rows_workflow", Context::new())
            .await
            .expect("schedule");

        let dal = DAL::new(database);
        let rows = dal
            .task_execution()
            .get_all_tasks_for_workflow(UniversalUuid(execution_id))
            .await
            .expect("task rows");
        assert_eq!(rows.len(), 2);
        let row = |suffix: &str| {
            rows.iter()
                .find(|t| t.task_name.ends_with(suffix))
                .unwrap_or_else(|| panic!("a row for {suffix}: {rows:?}"))
        };
        let big = row("::big");
        assert_eq!(big.pool.as_deref(), Some("large"));
        assert_eq!(big.cpu_request_millis, Some(500));
        assert_eq!(big.memory_request_bytes, Some(32 << 30));
        assert_eq!(big.fleet_agent_id, None);
        let plain = row("::plain");
        assert_eq!(plain.pool, None);
        assert_eq!(plain.cpu_request_millis, None);
        assert_eq!(plain.memory_request_bytes, None);
    }
}
