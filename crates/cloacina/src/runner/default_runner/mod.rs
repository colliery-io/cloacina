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

//! Default runner for workflow execution.
//!
//! This module gives the DefaultRunner, which coordinates workflow scheduling
//! and task execution. It joins the TaskScheduler and the TaskExecutor in
//! one interface.
//!
//! ## Components
//!
//! - `DefaultRunner`: Main runner struct
//! - `DefaultRunnerConfig`: Configuration options
//! - `DefaultRunnerBuilder`: Creates runners with custom settings

mod config;
pub(crate) mod cron_api;
#[cfg(all(test, feature = "sqlite"))]
mod quiet_log_tests;
mod reactor_subscriptions_api;
mod service_manager;
mod services;
mod workflow_executor_impl;
mod workflow_result;

pub use config::{DefaultRunnerBuilder, DefaultRunnerConfig, DefaultRunnerConfigBuilder};
pub use reactor_subscriptions_api::DalReactorSubscriptionRegistrar;

use std::sync::Arc;
use tokio::sync::RwLock;

use crate::Database;
use crate::Runtime;
use crate::Scheduler;
use crate::TaskScheduler;
use crate::dal::DAL;
use crate::dispatcher::{DefaultDispatcher, Dispatcher, TaskExecutor};
use crate::executor::ThreadTaskExecutor;
use crate::executor::types::ExecutorConfig;
use crate::executor::workflow_executor::WorkflowExecutionError;

use service_manager::ServiceManager;

/// Default runner that coordinates workflow scheduling and task execution.
///
/// It holds only top-level state: runtime, database, config and the task
/// scheduler. All background services (cron, recovery, registry reconciler,
/// graph scheduler, stale-claim sweeper, ...) live in the
/// `ServiceManager`, which owns their handles and their shutdown.
///
/// # Shutdown
///
/// Call [`shutdown()`](Self::shutdown) before you drop the runner.
/// It stops background tasks gracefully and releases database connections.
#[must_use = "DefaultRunner runs background tasks; call shutdown() before dropping"]
pub struct DefaultRunner {
    /// Scoped runtime that holds isolated registries for tasks, workflows and triggers
    pub(super) runtime: Arc<Runtime>,
    /// Database connection for persistence and state
    pub(super) database: Database,
    /// Configuration parameters for the runner
    pub(super) config: DefaultRunnerConfig,
    /// Task scheduler that schedules workflow executions
    pub(super) scheduler: Arc<TaskScheduler>,
    /// Owns the lifecycle of each background service, and typed accessor slots.
    pub(super) service_manager: Arc<RwLock<ServiceManager>>,
    /// Shared wake signal for the timer-driven cron scheduler (CLOACINA-T-0743).
    /// The cron registrar and the cron API of the runner call `notify_one`
    /// after they change schedules. The scheduler then re-arms its sleep
    /// at once and does not wait for the backstop.
    pub(super) cron_change: Arc<tokio::sync::Notify>,
    /// Where the poll triggers of packages loaded from their metadata
    /// document send their polls (CLOACINA-T-1077). Empty until the server
    /// sets a dispatcher; shared with the reconciler.
    pub(super) poll_dispatcher: crate::trigger::PollDispatcherSlot,
    /// The registry reconciler, for the in-process executor (CLOACINA-T-1639).
    /// It gives the tasks of the package version that an execution started on.
    pub(super) reconciler_slot: crate::registry::reconciler::ReconcilerSlot,
    /// True for a clone. The services and each execution hold clones, so only
    /// the drop of the first runner tells about a missing `shutdown()`.
    pub(super) is_clone: bool,
}

impl DefaultRunner {
    /// Creates a new default runner with default configuration
    ///
    /// # Errors
    /// Returns an error when [`with_config`](Self::with_config) fails.
    pub async fn new(database_url: &str) -> Result<Self, WorkflowExecutionError> {
        Self::with_config(database_url, DefaultRunnerConfig::default()).await
    }

    /// Creates a `DefaultRunnerBuilder` to configure the runner
    pub fn builder() -> DefaultRunnerBuilder {
        DefaultRunnerBuilder::new()
    }

    /// Creates a new runner with PostgreSQL schema-based multi-tenancy
    ///
    /// # Errors
    /// Returns `Configuration` when the schema name is not valid.
    /// Returns an error when the build of the runner fails.
    pub async fn with_schema(
        database_url: &str,
        schema: &str,
    ) -> Result<Self, WorkflowExecutionError> {
        Self::builder()
            .database_url(database_url)
            .schema(schema)
            .build()
            .await
    }

    /// Creates a new runner with custom configuration
    ///
    /// # Errors
    /// Returns `Configuration` when the database URL is not valid.
    /// Returns `DatabaseConnection` when the migrations fail.
    /// Returns an error when [`with_database`](Self::with_database) fails.
    pub async fn with_config(
        database_url: &str,
        config: DefaultRunnerConfig,
    ) -> Result<Self, WorkflowExecutionError> {
        // Initialize database. An unknown URL is an error, not a panic
        // (CLOACINA-T-1206).
        let database =
            Database::try_new_with_schema(database_url, "cloacina", config.db_pool_size(), None)
                .map_err(|e| WorkflowExecutionError::Configuration {
                    message: e.to_string(),
                })?;

        // Run migrations
        database
            .run_migrations()
            .await
            .map_err(|e| WorkflowExecutionError::DatabaseConnection { message: e })?;

        Self::with_database(database, config, None).await
    }

    /// CLOACINA-T-0580: constructs a runner around a `Database` that is ready.
    /// Optionally, runners share one inventory-seeded `Runtime`.
    ///
    /// `TenantRunnerCache` calls it to start one `DefaultRunner` per tenant.
    /// Each tenant has its own `Database` (from `TenantDatabaseCache`).
    /// All of them share the same `Runtime` `Arc`, so there is one copy of
    /// the inventory (TaskRegistry, WorkflowRegistry, etc.), not one per tenant.
    ///
    /// This path does NOT run migrations. The caller must migrate the schema
    /// first (the tenant-creation flow does this in
    /// `DatabaseAdmin::create_tenant`).
    ///
    /// # Errors
    /// Returns an error when [`with_database_secrets`](Self::with_database_secrets) fails.
    pub async fn with_database(
        database: Database,
        config: DefaultRunnerConfig,
        shared_runtime: Option<Arc<Runtime>>,
    ) -> Result<Self, WorkflowExecutionError> {
        Self::with_database_secrets(database, config, shared_runtime, None).await
    }

    /// [`Self::with_database`] with a side channel for secret resolution
    /// (CLOACINA-T-0858 / COLLIERY-I-0132 D-1). The in-process thread executor gets it,
    /// so `context.secret(...)` resolves for tasks that execute locally.
    /// Hosts that construct runners per tenant (cloacina-server's
    /// `TenantRunnerCache`) pass a tenant-scoped
    /// [`crate::security::SecretStoreResolver`]. `None` keeps the
    /// fail-closed "secrets backend not configured" behavior.
    ///
    /// # Errors
    /// Returns `Executor` when the task scheduler cannot start.
    /// Returns an error when a background service cannot start.
    pub async fn with_database_secrets(
        database: Database,
        config: DefaultRunnerConfig,
        shared_runtime: Option<Arc<Runtime>>,
        secret_resolver: Option<Arc<dyn cloacina_workflow::secret::SecretResolver>>,
    ) -> Result<Self, WorkflowExecutionError> {
        // CLOACINA-T-0924: `cloacina-server` hands EVERY tenant's runner the same
        // `Runtime` allocation (`TenantRunnerCache::shared_runtime`), so bind
        // this runner's handle to its own tenant. The registries underneath are
        // keyed `(tenant, name)`; everything this constructor builds
        // (TaskScheduler, ThreadTaskExecutor, and later the reconciler and cron
        // scheduler) clones the handle and therefore inherits the scope, so two
        // tenants shipping a workflow called `pipeline` no longer collide.
        // Registries stay shared — only the view differs.
        let runtime = Arc::new(
            shared_runtime
                .unwrap_or_else(|| Arc::new(Runtime::new()))
                .scoped_to_tenant(config.tenant_id()),
        );

        // Create scheduler with the scoped runtime
        let scheduler =
            TaskScheduler::with_poll_interval(database.clone(), config.scheduler_poll_interval())
                .await
                .map_err(|e| WorkflowExecutionError::Executor(e.into()))?
                .with_runtime(runtime.clone())
                .with_priority_aging_interval(config.priority_aging_interval());

        // Create task executor
        let executor_config = ExecutorConfig {
            max_concurrent_tasks: config.max_concurrent_tasks(),
            task_timeout: config.task_timeout(),
            enable_claiming: config.enable_claiming(),
            heartbeat_interval: config.heartbeat_interval(),
            context_limits: config.context_limits(),
        };

        let reconciler_slot = crate::registry::reconciler::ReconcilerSlot::default();
        let executor = ThreadTaskExecutor::with_runtime_and_registry(
            database.clone(),
            Arc::new(crate::task::TaskRegistry::new()),
            runtime.clone(),
            executor_config,
        )
        // CLOACINA-T-0858: thread the secret side channel so task contexts can
        // resolve secrets on the in-process execution path.
        .with_secret_resolver(secret_resolver)
        // CLOACINA-T-1081: the server reads only declared secrets.
        .with_secret_grants(config.secret_grants())
        .with_reconciler_slot(reconciler_slot.clone());

        // Configure dispatcher for push-based task execution. Every task is sent
        // to the one configured executor key (CLOACINA-T-0640).
        let dal = DAL::new(database.clone());
        let dispatcher = DefaultDispatcher::new(dal, config.default_executor());

        dispatcher.register_executor("default", Arc::new(executor) as Arc<dyn TaskExecutor>);

        let scheduler = scheduler.with_dispatcher(Arc::new(dispatcher));

        let default_runner = Self {
            runtime,
            database,
            config,
            scheduler: Arc::new(scheduler),
            service_manager: Arc::new(RwLock::new(ServiceManager::new())),
            cron_change: Arc::new(tokio::sync::Notify::new()),
            poll_dispatcher: crate::trigger::empty_poll_dispatcher_slot(),
            reconciler_slot,
            is_clone: false,
        };

        // Start the background services immediately
        default_runner.start_background_services().await?;

        Ok(default_runner)
    }

    /// Returns a reference to the database.
    pub fn database(&self) -> &Database {
        &self.database
    }

    /// Sets who limits the priority that a package declares
    /// (CLOACINA-T-1045). A server sets it on each runner: the limit is that
    /// of the publisher of the package when an execution starts. With no
    /// authority, the scheduler uses a declared priority as it is.
    pub fn set_priority_authority(
        &self,
        authority: Arc<dyn crate::execution_planner::PriorityAuthority>,
    ) {
        self.scheduler.set_priority_authority(authority);
    }

    /// Returns the DAL for database operations.
    pub fn dal(&self) -> DAL {
        DAL::new(self.database.clone())
    }

    /// Registers one more `TaskExecutor` on the dispatcher of the runner,
    /// under an executor key (CLOACINA-T-0633). The constructor registers the
    /// `"default"` thread executor. With this call, a host (e.g.
    /// `cloacina-server`) adds more backends, such as the `FleetExecutor`
    /// under key `"fleet"`. The server can then select it through
    /// `default_executor` (CLOACINA-T-0640).
    ///
    /// Returns `true` if it registers the executor. Returns `false` if the
    /// scheduler has no dispatcher (push-based execution is off).
    pub fn register_executor(&self, key: &str, executor: Arc<dyn TaskExecutor>) -> bool {
        if let Some(dispatcher) = self.scheduler.dispatcher() {
            dispatcher.register_executor(key, executor);
            true
        } else {
            false
        }
    }

    /// Returns `true` if the dispatcher of this runner has an executor under
    /// `key`. Returns `false` when there is no dispatcher (push-based
    /// execution is off). The host calls it at startup to validate the
    /// `default_executor` key of the config (CLOACINA-T-0640).
    pub fn has_executor(&self, key: &str) -> bool {
        self.scheduler
            .dispatcher()
            .map(|d| d.has_executor(key))
            .unwrap_or(false)
    }

    /// Returns a handle to the scoped `Runtime` this runner uses.
    pub fn runtime(&self) -> Arc<Runtime> {
        self.runtime.clone()
    }

    /// Returns the unified scheduler if it is on.
    pub async fn unified_scheduler(&self) -> Option<Arc<Scheduler>> {
        self.service_manager.read().await.unified_scheduler.clone()
    }

    /// Asks the registry reconciler of this runner to load, now, the packages in
    /// service that it has not loaded yet (CLOACINA-T-1312). See
    /// [`crate::registry::RegistryReconciler::reconcile_now`]. `None` when the
    /// runner has no reconciler.
    pub async fn load_packages_now(
        &self,
        timeout: std::time::Duration,
    ) -> Option<crate::registry::ReconcileNow> {
        let reconciler = self
            .service_manager
            .read()
            .await
            .registry_reconciler
            .clone()?;
        Some(reconciler.reconcile_now(timeout).await)
    }

    /// The earlier package versions that the reconciler keeps for the runs
    /// that started on them (CLOACINA-T-1639), as `name version`, in order.
    #[cfg(any(test, feature = "test-support"))]
    pub fn earlier_versions(&self) -> Vec<String> {
        self.reconciler_slot
            .get()
            .map(|reconciler| reconciler.earlier_version_names())
            .unwrap_or_default()
    }

    /// Wakes the timer-driven cron scheduler, so it reads the due set again
    /// (CLOACINA-T-0927).
    ///
    /// `register_cron_workflow*`, `set_cron_schedule_enabled` and
    /// `delete_cron_schedule` do this for themselves.
    /// `register_cron_workflow_instance*`, `unregister_workflow_instance` and
    /// `update_cron_schedule` do not.
    /// Other code that writes a cron `schedules` row directly
    /// through the DAL must call this. An example is the named-instance
    /// routes of the server. Without the call, the scheduler sleeps until an
    /// old cached due time, and the new schedule does not fire.
    pub fn notify_cron_change(&self) {
        self.cron_change.notify_one();
    }

    /// A cron registrar on the database of this runner (CLOACINA-T-1230).
    /// It is for a registry reconciler that the host makes itself, as
    /// `cloacinactl daemon` does. The cron and poll triggers of a loaded
    /// package become schedules of this runner. The registrar wakes the cron
    /// scheduler of the runner for them.
    pub fn cron_registrar(&self) -> Arc<dyn crate::registry::CronWorkflowRegistrar> {
        Arc::new(cron_api::DalCronRegistrar::new(
            self.database.clone(),
            self.cron_change.clone(),
        ))
    }

    /// Sets the graph scheduler that gets computation graph packages.
    /// The registry reconciler shares the slot that this call fills, so it
    /// routes CG packages to the scheduler after the call.
    ///
    /// This also starts the supervision loop of the scheduler
    /// (CLOACINA-T-1227): a reactor or accumulator that crashes restarts
    /// with backoff. The scheduler owns the loop; `shutdown_all` on the
    /// scheduler stops it.
    ///
    /// A scheduler with no DAL gets this runner's database and tenant
    /// (CLOACINA-T-1224). Its reactors then write their fires. A workflow
    /// that `subscribe_workflow_to_reactor` subscribes runs when the reactor
    /// fires. A scheduler that has a DAL keeps it.
    pub async fn set_graph_scheduler(
        &self,
        scheduler: Arc<crate::computation_graph::scheduler::ComputationGraphScheduler>,
    ) {
        scheduler.adopt_runner_store(
            crate::dal::DAL::new(self.database.clone()),
            self.config.tenant_id(),
        );
        scheduler.ensure_supervision(crate::computation_graph::scheduler::SUPERVISION_INTERVAL);
        let slot = self.service_manager.read().await.graph_scheduler.clone();
        *slot.write().await = Some(scheduler);
    }

    /// Sets where the poll triggers of packages loaded from their metadata
    /// document send their polls (CLOACINA-T-1077). The server sets one that
    /// sends each poll to an agent of the tenant of the runner. You can call
    /// it after the services start: the triggers read the slot at each poll.
    pub fn set_poll_dispatcher(&self, dispatcher: Arc<dyn crate::trigger::PollDispatcher>) {
        *self
            .poll_dispatcher
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(dispatcher);
    }

    /// Gracefully shuts down the executor and its background services, and
    /// closes the runner's database connection pool.
    ///
    /// # Errors
    /// Returns an error when [`shutdown_services`](Self::shutdown_services) fails.
    pub async fn shutdown(&self) -> Result<(), WorkflowExecutionError> {
        self.shutdown_services().await?;
        // Close the pool and wait for the connections in use to close, so a
        // new runner on the same SQLite file does not find it locked
        // (CLOACINA-T-1363). The wait has a cap: a task that never gives its
        // connection back does not stop the shutdown.
        let open = self
            .database
            .close_and_wait(std::time::Duration::from_secs(5))
            .await;
        if open > 0 {
            tracing::warn!(
                open,
                "database connections still open 5 s after the runner shut down"
            );
        }
        Ok(())
    }

    /// Gracefully shuts down the executor and its background services, and
    /// leaves the database connection pool open (CLOACINA-T-1152). Use it
    /// for a runner on a `Database` that other code also uses. The pool
    /// closes when the code drops its last clone.
    ///
    /// # Errors
    /// The current code returns no error. It logs each service that fails to stop.
    pub async fn shutdown_services(&self) -> Result<(), WorkflowExecutionError> {
        self.service_manager.write().await.shutdown_all().await
    }
}

impl Clone for DefaultRunner {
    fn clone(&self) -> Self {
        Self {
            runtime: self.runtime.clone(),
            database: self.database.clone(),
            config: self.config.clone(),
            scheduler: self.scheduler.clone(),
            service_manager: self.service_manager.clone(),
            // Share the SAME Notify across clones so a cron-change signal from
            // any runner handle reaches the one scheduler loop (CLOACINA-T-0743).
            cron_change: self.cron_change.clone(),
            poll_dispatcher: self.poll_dispatcher.clone(),
            reconciler_slot: self.reconciler_slot.clone(),
            is_clone: true,
        }
    }
}

/// Tells the user of a runner that they did not call `shutdown()`. `Drop` is not
/// async, so it cannot do the shutdown.
impl Drop for DefaultRunner {
    fn drop(&mut self) {
        // A shutdown in progress holds the lock (CLOACINA-T-1614).
        let not_shut_down = !self.is_clone
            && self
                .service_manager
                .try_read()
                .is_ok_and(|services| !services.is_shut_down());
        if not_shut_down {
            tracing::info!("DefaultRunner dropping - consider calling shutdown() explicitly");
        }
    }
}
