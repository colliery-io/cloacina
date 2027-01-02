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

//! Background service construction and registration for the DefaultRunner.
//!
//! This module builds each service, wraps it in a [`BackgroundService`]
//! adapter, and registers it with the [`ServiceManager`] of the runner.
//! From then on, the manager owns the lifecycle.

use crate::registry::RegistryDal;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

use crate::dal::DAL;
use crate::dal::FileBlobStore;
use crate::dal::PackageBlobStore;
use crate::executor::workflow_executor::WorkflowExecutionError;
use crate::registry::traits::WorkflowRegistry;
use crate::registry::{RegistryReconciler, WorkflowRegistryImpl};
use crate::{Scheduler, SchedulerConfig};

use super::DefaultRunner;
use super::service_manager::{
    CronRecoveryServiceWrapper, RegistryReconcilerService, ServiceManager,
    StaleClaimSweeperService, TaskSchedulerService, TriggerSchedulerService,
};

impl DefaultRunner {
    /// Creates the tracing span of a background service of this runner.
    ///
    /// The span has no parent. A server makes the runner of a tenant during a
    /// request, and the services run long after that request ended
    /// (CLOACINA-T-1614).
    pub(super) fn create_runner_span(&self, operation: &str) -> tracing::Span {
        if let (Some(runner_id), Some(runner_name)) =
            (self.config.runner_id(), self.config.runner_name())
        {
            tracing::info_span!(
                parent: None,
                "runner_task",
                runner_id = %runner_id,
                runner_name = %runner_name,
                operation = operation,
                component = "cloacina_runner"
            )
        } else {
            tracing::info_span!(
                parent: None,
                "runner_task",
                operation = operation,
                component = "cloacina_runner"
            )
        }
    }

    /// Constructs each background service that the config turns on,
    /// registers it with the service manager, and starts them all.
    pub(super) async fn start_background_services(&self) -> Result<(), WorkflowExecutionError> {
        tracing::info!("Starting background services");

        let mut manager = self.service_manager.write().await;

        // Always: per-runner task scheduler.
        manager.register(Box::new(TaskSchedulerService::new(
            self.scheduler.clone(),
            self.create_runner_span("task_scheduler"),
        )));

        // Unified scheduler covers both cron and trigger scheduling.
        if self.config.enable_cron_scheduling() || self.config.enable_trigger_scheduling() {
            self.register_unified_scheduler(&mut manager).await?;
        }

        // Cron recovery is gated by cron + recovery flags.
        if self.config.enable_cron_scheduling() && self.config.cron_enable_recovery() {
            self.register_cron_recovery(&mut manager).await?;
        }

        // Registry reconciler must be wired before the graph scheduler is
        // installed externally.
        if self.config.enable_registry_reconciler() {
            self.register_registry_reconciler(&mut manager).await?;
        }

        // Stale-claim sweeper (crash-recovery: reclaims claims whose owner
        // stopped heart-beating) runs when claiming is on AND recovery is
        // enabled. `enable_recovery` previously gated nothing — wiring it here
        // gives the flag its expected meaning so `enable_recovery(false)` is no
        // longer a silent no-op. (CLOACINA-T-0667)
        if self.config.enable_claiming() && self.config.enable_recovery() {
            self.register_stale_claim_sweeper(&mut manager).await?;
        }

        manager.start_all().await?;

        Ok(())
    }

    async fn register_unified_scheduler(
        &self,
        manager: &mut ServiceManager,
    ) -> Result<(), WorkflowExecutionError> {
        tracing::info!("Registering unified scheduler");

        let (inner_tx, inner_rx) = watch::channel(false);

        let scheduler_config = SchedulerConfig {
            cron_poll_interval: self.config.cron_poll_interval(),
            max_catchup_executions: self.config.cron_max_catchup_executions(),
            // CLOACINA-T-1020 — a schedule held at its limit on active runs
            // is looked at again each second (and when one of its runs ends).
            cron_held_poll_interval: Duration::from_secs(1),
            trigger_base_poll_interval: self.config.trigger_base_poll_interval(),
            trigger_poll_timeout: self.config.trigger_poll_timeout(),
            // COLLIERY-I-0099 / CLOACINA-T-0599 — defaults match the unified
            // scheduler's base tick rate; runtime override can ship later.
            reactor_poll_interval: self.config.trigger_base_poll_interval(),
            reactor_poll_batch_limit: 100,
            // COLLIERY-I-0099 / CLOACINA-T-0601 — prune `reactor_firings` rows
            // older than 7 days, sweep every hour. Tunable via
            // `SchedulerConfig` for tests / niche deployments.
            reactor_firings_prune_interval: Duration::from_secs(60 * 60),
            reactor_firings_retention: Duration::from_secs(7 * 24 * 60 * 60),
        };

        let dal = DAL::new(self.database.clone());
        let unified_scheduler = Scheduler::new(
            Arc::new(dal),
            Arc::new(self.clone()),
            scheduler_config,
            inner_rx,
            self.runtime.clone(),
            self.cron_change.clone(),
        )
        .with_cron_recovery(self.config.cron_enable_recovery());
        let unified_scheduler = Arc::new(unified_scheduler);

        manager.unified_scheduler = Some(unified_scheduler.clone());
        manager.register(Box::new(TriggerSchedulerService::new(
            unified_scheduler,
            inner_tx,
            self.create_runner_span("unified_scheduler"),
        )));

        Ok(())
    }

    async fn register_cron_recovery(
        &self,
        manager: &mut ServiceManager,
    ) -> Result<(), WorkflowExecutionError> {
        tracing::info!("Registering cron recovery service");

        let (inner_tx, inner_rx) = watch::channel(false);

        let recovery_config = crate::CronRecoveryConfig {
            check_interval: self.config.cron_recovery_interval(),
            lost_threshold_minutes: self.config.cron_lost_threshold_minutes(),
            max_recovery_age: self.config.cron_max_recovery_age(),
            max_recovery_attempts: self.config.cron_max_recovery_attempts(),
            recover_disabled_schedules: false,
            // CLOACINA-T-0926 claim liveness. Not runner-configurable: these are
            // internal to how the recovery service proves it is still alive
            // while a re-fire runs, not a scheduling knob.
            claim_heartbeat_interval: crate::CronRecoveryConfig::default().claim_heartbeat_interval,
            claim_stale_after: crate::CronRecoveryConfig::default().claim_stale_after,
        };

        let dal = DAL::new(self.database.clone());
        let recovery_service = crate::CronRecoveryService::new(
            Arc::new(dal),
            Arc::new(self.clone()),
            recovery_config,
            inner_rx,
        );
        let recovery_service = Arc::new(recovery_service);

        manager.cron_recovery = Some(recovery_service.clone());
        manager.register(Box::new(CronRecoveryServiceWrapper::new(
            recovery_service,
            inner_tx,
            self.create_runner_span("cron_recovery"),
        )));

        Ok(())
    }

    async fn register_registry_reconciler(
        &self,
        manager: &mut ServiceManager,
    ) -> Result<(), WorkflowExecutionError> {
        tracing::info!("Registering registry reconciler");

        let (inner_tx, inner_rx) = watch::channel(false);

        // CLOACINA-T-1075: the reconciler config carries the package load
        // mode, in process unless the server says otherwise.
        let reconciler_config = self.config.reconciler_config();

        // An upload to the registry of the runner counts the same keys as a load.
        let author_trust = crate::security::AuthorTrust {
            org_ids: reconciler_config.signature_org_ids(),
            database: reconciler_config
                .signature_trust_database
                .clone()
                .unwrap_or_else(|| self.database.clone()),
            required: reconciler_config.require_signatures,
        };

        // CLOACINA-T-1748: the cancel after a revoke tells the executor.
        let dispatcher = self.scheduler.dispatcher();

        let workflow_registry_result = match self.config.registry_storage_backend() {
            "filesystem" => {
                let storage_path = self
                    .config
                    .registry_storage_path()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| std::env::temp_dir().join("cloacina_registry"));

                let storage = FileBlobStore::new(storage_path);
                WorkflowRegistryImpl::new(storage, self.database.clone())
                    .map(|registry| {
                        let registry = registry.with_dispatcher(dispatcher);
                        Arc::new(registry.author_trust(author_trust)) as Arc<dyn WorkflowRegistry>
                    })
                    .map_err(|e| format!("Failed to create filesystem workflow registry: {}", e))
            }
            "sqlite" | "postgres" | "database" => {
                let dal = DAL::new(self.database.clone());
                let storage = PackageBlobStore::new(self.database.clone());
                let registry_dal = dal
                    .workflow_registry(storage)
                    .with_dispatcher(dispatcher)
                    .author_trust(author_trust);
                Ok(Arc::new(registry_dal) as Arc<dyn WorkflowRegistry>)
            }
            backend => Err(format!(
                "Unknown registry storage backend: {}. Valid options: filesystem, sqlite, postgres, database",
                backend
            )),
        };

        let workflow_registry_arc = match workflow_registry_result {
            Ok(arc) => arc,
            Err(e) => {
                tracing::error!("Failed to create workflow registry: {}", e);
                return Ok(());
            }
        };

        let mut registry_reconciler =
            RegistryReconciler::new(workflow_registry_arc.clone(), reconciler_config, inner_rx)
                .map_err(|e| WorkflowExecutionError::Configuration {
                    message: format!("Failed to create registry reconciler: {}", e),
                })?;

        // Share the manager's graph scheduler slot so that a later
        // `set_graph_scheduler()` is observable to the reconciler.
        registry_reconciler.set_graph_scheduler_slot(manager.graph_scheduler.clone());
        // CLOACINA-T-1077: poll triggers loaded from a metadata document send
        // their polls through the dispatcher the server sets later.
        registry_reconciler.set_poll_dispatcher_slot(self.poll_dispatcher.clone());
        registry_reconciler = registry_reconciler.with_runtime(self.runtime.clone());

        // CLOACINA-T-0553 follow-up: wire a cron registrar so packaged
        // `#[trigger(cron = ...)]` declarations land as schedules at
        // load time without depending on the standalone daemon's
        // bespoke post-reconcile hook (which never fired in
        // server / embedded-runner contexts). Skip when cron is
        // disabled in config — `step_write_cron_schedules` will warn
        // explicitly in that case.
        if self.config.enable_cron_scheduling() {
            use crate::runner::default_runner::cron_api::DalCronRegistrar;
            let registrar = std::sync::Arc::new(DalCronRegistrar::new(
                self.database.clone(),
                self.cron_change.clone(),
            ));
            registry_reconciler.set_cron_registrar(registrar);
        }

        // CLOACINA-T-1224: the reactor subscriptions packaged workflows
        // declare are written to the runner's database at load.
        registry_reconciler.set_subscription_registrar(std::sync::Arc::new(
            crate::runner::default_runner::DalReactorSubscriptionRegistrar::new(
                self.database.clone(),
            ),
        ));

        manager.workflow_registry = Some(workflow_registry_arc);

        // CLOACINA-T-1312: shared, so a route can ask for a pass now.
        let registry_reconciler = Arc::new(registry_reconciler);
        manager.registry_reconciler = Some(registry_reconciler.clone());
        // CLOACINA-T-1639: before the scheduler starts, so the first task has it.
        let _ = self.reconciler_slot.set(registry_reconciler.clone());
        manager.register(Box::new(RegistryReconcilerService::new(
            registry_reconciler,
            inner_tx,
            self.create_runner_span("registry_reconciler"),
        )));

        Ok(())
    }

    async fn register_stale_claim_sweeper(
        &self,
        manager: &mut ServiceManager,
    ) -> Result<(), WorkflowExecutionError> {
        use crate::execution_planner::stale_claim_sweeper::{
            StaleClaimSweeper, StaleClaimSweeperConfig,
        };

        tracing::info!("Registering stale claim sweeper");

        let (inner_tx, inner_rx) = watch::channel(false);

        let sweeper_config = StaleClaimSweeperConfig {
            sweep_interval: self.config.stale_claim_sweep_interval(),
            stale_threshold: self.config.stale_claim_threshold(),
            // CLOACINA-T-1084: a runner that sends its tasks to the fleet has
            // the fleet executor, which takes over the stale fleet dispatches
            // itself (`cloacina-server`). Any other runner sweeps them all.
            leave_fleet_dispatches: self.config.default_executor() == "fleet",
            ..StaleClaimSweeperConfig::default()
        };

        let dal = DAL::new(self.database.clone());
        let sweeper = StaleClaimSweeper::new(Arc::new(dal), sweeper_config, inner_rx);

        manager.register(Box::new(StaleClaimSweeperService::new(
            sweeper,
            inner_tx,
            self.create_runner_span("stale_claim_sweeper"),
        )));

        Ok(())
    }
}
