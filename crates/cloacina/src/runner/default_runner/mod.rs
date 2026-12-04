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
//! This module provides the DefaultRunner which coordinates workflow scheduling
//! and task execution. It combines the functionality of the TaskScheduler and
//! TaskExecutor into a unified interface.
//!
//! ## Components
//!
//! - `DefaultRunner`: Main runner struct
//! - `DefaultRunnerConfig`: Configuration options
//! - `DefaultRunnerBuilder`: Builder for creating runners with custom settings

mod config;
pub(crate) mod cron_api;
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
/// Holds only top-level state — runtime, database, config, and the task
/// scheduler. All background services (cron, recovery, registry reconciler,
/// graph scheduler, stale-claim sweeper, ...) live inside the
/// [`ServiceManager`], which owns their handles and shutdown wiring.
///
/// # Shutdown
///
/// Call [`shutdown()`](Self::shutdown) before dropping to gracefully stop
/// background tasks and release database connections.
#[must_use = "DefaultRunner runs background tasks; call shutdown() before dropping"]
pub struct DefaultRunner {
    /// Scoped runtime holding isolated registries for tasks, workflows, and triggers
    pub(super) runtime: Arc<Runtime>,
    /// Database connection for persistence and state management
    pub(super) database: Database,
    /// Configuration parameters for the runner
    pub(super) config: DefaultRunnerConfig,
    /// Task scheduler for managing workflow execution scheduling
    pub(super) scheduler: Arc<TaskScheduler>,
    /// Owns the lifecycle of every background service plus typed accessor slots.
    pub(super) service_manager: Arc<RwLock<ServiceManager>>,
    /// Shared wake signal for the timer-driven cron scheduler (CLOACI-T-0743).
    /// The cron registrar and the runner's cron API call `notify_one` after
    /// mutating schedules so the scheduler re-arms its sleep immediately
    /// instead of waiting for the backstop.
    pub(super) cron_change: Arc<tokio::sync::Notify>,
    /// Where the poll triggers of packages loaded from their metadata
    /// document send their polls (CLOACINA-T-1077). Empty until the server
    /// sets a dispatcher; shared with the reconciler.
    pub(super) poll_dispatcher: crate::trigger::PollDispatcherSlot,
}

impl DefaultRunner {
    /// Creates a new default runner with default configuration
    pub async fn new(database_url: &str) -> Result<Self, WorkflowExecutionError> {
        Self::with_config(database_url, DefaultRunnerConfig::default()).await
    }

    /// Creates a builder for configuring the executor
    pub fn builder() -> DefaultRunnerBuilder {
        DefaultRunnerBuilder::new()
    }

    /// Creates a new executor with PostgreSQL schema-based multi-tenancy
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

    /// Creates a new unified executor with custom configuration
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

    /// CLOACI-T-0580: construct a runner around a pre-built `Database`,
    /// optionally sharing an inventory-seeded `Runtime` across runners.
    ///
    /// Used by `TenantRunnerCache` to spin up per-tenant `DefaultRunner`
    /// instances: each tenant has its own `Database` (from
    /// `TenantDatabaseCache`) but they all share the same `Runtime`
    /// `Arc` so inventory (TaskRegistry, WorkflowRegistry, etc.) isn't
    /// duplicated per-tenant.
    ///
    /// Migrations are NOT run by this path — the caller must have
    /// already migrated the schema (the tenant-creation flow does this
    /// in `DatabaseAdmin::create_tenant`).
    pub async fn with_database(
        database: Database,
        config: DefaultRunnerConfig,
        shared_runtime: Option<Arc<Runtime>>,
    ) -> Result<Self, WorkflowExecutionError> {
        Self::with_database_secrets(database, config, shared_runtime, None).await
    }

    /// [`Self::with_database`] plus a secret resolution side channel
    /// (CLOACI-T-0858 / I-0133 D-1) threaded onto the in-process thread
    /// executor, so `context.secret(...)` resolves for locally-executed
    /// tasks. Hosts that construct runners per tenant (cloacina-server's
    /// `TenantRunnerCache`) pass a tenant-scoped
    /// [`crate::security::SecretStoreResolver`]; `None` keeps the
    /// fail-closed "secrets backend not configured" behavior.
    pub async fn with_database_secrets(
        database: Database,
        config: DefaultRunnerConfig,
        shared_runtime: Option<Arc<Runtime>>,
        secret_resolver: Option<Arc<dyn cloacina_workflow::secret::SecretResolver>>,
    ) -> Result<Self, WorkflowExecutionError> {
        // CLOACI-T-0924: `cloacina-server` hands EVERY tenant's runner the same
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

        let executor = ThreadTaskExecutor::with_runtime_and_registry(
            database.clone(),
            Arc::new(crate::task::TaskRegistry::new()),
            runtime.clone(),
            executor_config,
        )
        // CLOACI-T-0858: thread the secret side channel so task contexts can
        // resolve secrets on the in-process execution path.
        .with_secret_resolver(secret_resolver)
        // CLOACINA-T-1081: the server reads only declared secrets.
        .with_secret_grants(config.secret_grants());

        // Configure dispatcher for push-based task execution. Every task is sent
        // to the one configured executor key (CLOACI-T-0640).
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
    /// of the package's publisher when a run starts. With none set, a
    /// declared priority is given as declared.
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

    /// Register an additional `TaskExecutor` on the runner's dispatcher under
    /// an executor key (CLOACI-T-0633). The `"default"` thread executor is
    /// registered at construction; this lets a host (e.g. `cloacina-server`)
    /// plug in extra backends — notably the `FleetExecutor` under key
    /// `"fleet"` — so the server can select it via `default_executor`
    /// (CLOACI-T-0640).
    ///
    /// Returns `true` if registered, `false` if the scheduler has no
    /// dispatcher configured (push-based execution disabled).
    pub fn register_executor(&self, key: &str, executor: Arc<dyn TaskExecutor>) -> bool {
        if let Some(dispatcher) = self.scheduler.dispatcher() {
            dispatcher.register_executor(key, executor);
            true
        } else {
            false
        }
    }

    /// Returns `true` if an executor is registered under `key` on this runner's
    /// dispatcher. Returns `false` when no dispatcher is configured (push-based
    /// execution disabled). Used to validate a configured `default_executor`
    /// key at startup (CLOACI-T-0640).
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

    /// Returns the unified scheduler if enabled.
    pub async fn unified_scheduler(&self) -> Option<Arc<Scheduler>> {
        self.service_manager.read().await.unified_scheduler.clone()
    }

    /// Ask this runner's registry reconciler to load, now, the packages in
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

    /// Wake the timer-driven cron scheduler so it re-reads the due set
    /// (CLOACI-T-0927).
    ///
    /// The embedded `register_cron_*` / `unregister_*` APIs do this for
    /// themselves. Anything that writes a cron `schedules` row through the DAL
    /// directly — notably the server's named-instance routes — must call this,
    /// or the scheduler keeps sleeping against a stale cached due-time and the
    /// new schedule does not fire.
    pub fn notify_cron_change(&self) {
        self.cron_change.notify_one();
    }

    /// A cron registrar on this runner's database (CLOACINA-T-1230), for a
    /// registry reconciler that the host makes itself, as `cloacinactl
    /// daemon` does: the cron and poll triggers of a loaded package become
    /// schedules of this runner, and its cron scheduler is woken for them.
    pub fn cron_registrar(&self) -> Arc<dyn crate::registry::CronWorkflowRegistrar> {
        Arc::new(cron_api::DalCronRegistrar::new(
            self.database.clone(),
            self.cron_change.clone(),
        ))
    }

    /// Set the graph scheduler for computation graph package routing.
    /// Must be called before `start_services()` so the reconciler can route CG packages.
    ///
    /// This also starts the scheduler's supervision loop (CLOACINA-T-1227): a
    /// crashed reactor or accumulator restarts with backoff. The scheduler
    /// owns the loop; `shutdown_all` on the scheduler stops it.
    ///
    /// A scheduler with no DAL gets this runner's database and tenant
    /// (CLOACINA-T-1224). Its reactors then write their firings, and a
    /// workflow subscribed with `subscribe_workflow_to_reactor` runs when the
    /// reactor fires. A scheduler that has a DAL keeps it.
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

    /// Set where the poll triggers of packages loaded from their metadata
    /// document send their polls (CLOACINA-T-1077). The server sets one that
    /// sends each poll to an agent of the runner's tenant. Can be called
    /// after the services started: the triggers read the slot at each poll.
    pub fn set_poll_dispatcher(&self, dispatcher: Arc<dyn crate::trigger::PollDispatcher>) {
        *self
            .poll_dispatcher
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(dispatcher);
    }

    /// Gracefully shuts down the executor and its background services, and
    /// closes the runner's database connection pool.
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
    /// leaves the database connection pool open (CLOACINA-T-1152). For a
    /// runner made on a `Database` that other code also uses: the pool is
    /// freed when its last clone is dropped.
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
            // any runner handle reaches the one scheduler loop (CLOACI-T-0743).
            cron_change: self.cron_change.clone(),
            poll_dispatcher: self.poll_dispatcher.clone(),
        }
    }
}

// Implement Drop for graceful shutdown
impl Drop for DefaultRunner {
    fn drop(&mut self) {
        // Note: Can't use async in Drop, but we can attempt shutdown
        // Users should call shutdown() explicitly for graceful shutdown
        tracing::info!("DefaultRunner dropping - consider calling shutdown() explicitly");
    }
}
