/*
 *  Copyright 2026 Colliery Software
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

//! The agent fleet of the server: the roster, the result inbox, the fleet
//! executors of the runners, and the heartbeat sweeper.

use super::LOG_TARGET;
use std::sync::Arc;

use anyhow::Result;
use cloacina::database::Database;
use tracing::{info, warn};

use super::Core;
use super::database::ExecutorPlan;
use super::graphs::{GraphLayer, Substrate};
use crate::{AppState, ServerRunConfig, ServerTenantDals};

/// The roster of agents and the rendezvous of their results. The fleet
/// executors and the agent routes share one of each.
pub(crate) struct FleetRoster {
    /// The roster of agents, in the database.
    pub(crate) agent_registry: Arc<crate::agent_registry::AgentRegistry>,
    /// The waits for agent results on this replica.
    pub(crate) fleet_coordinator: Arc<crate::fleet_coordinator::FleetCoordinator>,
}

/// Makes the roster and the result coordinator, and starts the loop of the
/// result inbox. On Postgres, with the fleet executor, it also starts the
/// `LISTEN` task of the inbox.
pub(crate) fn start_roster(
    config: &ServerRunConfig,
    plan: &ExecutorPlan,
    admin_database: &Database,
    graphs: &GraphLayer,
    substrate: &Substrate,
) -> FleetRoster {
    let agent_heartbeat_interval_s = config.agent_heartbeat_interval_s;
    let agent_liveness_misses = config.agent_liveness_misses;
    let unified_dal = &graphs.unified_dal;
    let substrate_shutdown_rx = &substrate.shutdown_rx;
    // Fleet (COLLIERY-I-0113 / CLOACINA-T-0633): shared roster + result-rendezvous so the
    // FleetExecutor (registered on the runner's dispatcher below) and the agent
    // HTTP routes (which read the same AppState) operate on one instance each.
    // CLOACINA-T-0916: the roster is DB-backed (`fleet_agents`, admin schema) so
    // registration/heartbeats/selection/reclaim are correct across replicas;
    // "live" = heartbeat within interval × allowed misses (CLOACINA-T-0639). Only the
    // one-time secret-key pools stay replica-local (see agent_registry.rs).
    let agent_liveness_window = std::time::Duration::from_secs(
        agent_heartbeat_interval_s.max(1) as u64 * agent_liveness_misses.max(1) as u64,
    );
    let agent_registry = Arc::new(crate::agent_registry::AgentRegistry::new(
        admin_database.clone(),
        agent_liveness_window,
    ));
    let fleet_coordinator = Arc::new(crate::fleet_coordinator::FleetCoordinator::new());

    // CLOACINA-T-1015: an agent posts its report to any replica. A replica
    // with no wait for it stores it in `fleet_result_inbox` (admin schema);
    // this loop gives the stored reports to the waits of THIS replica and
    // deletes the reports nobody took. It runs on every server, because the
    // result route stores on every server. The LISTEN connection for the
    // insert NOTIFY is opened only where the fleet executor runs: only there
    // can a wait exist. Without it the loop still reads on its slow tick.
    {
        let result_inbox_wake = cloacina::delivery::WakeHandle::new();
        tokio::spawn(crate::fleet_coordinator::run_result_inbox(
            fleet_coordinator.clone(),
            unified_dal.clone(),
            result_inbox_wake.clone(),
            substrate_shutdown_rx.clone(),
        ));
        #[cfg(feature = "postgres")]
        if plan.use_fleet {
            tokio::spawn(cloacina::delivery::run_pg_listener(
                config.database_url.clone(),
                crate::fleet_coordinator::RESULT_INBOX_CHANNEL.to_string(),
                result_inbox_wake,
                substrate_shutdown_rx.clone(),
            ));
        }
    }
    FleetRoster {
        agent_registry,
        fleet_coordinator,
    }
}

/// Makes the cache of the tenant runners, and the fleet secret resolver
/// factory that the fleet executors share. With the fleet executor, each
/// new tenant runner gets its own fleet executor and poll dispatcher.
pub(crate) fn build_tenant_runners(
    config: &ServerRunConfig,
    core: &Core,
    priority_lookup: &crate::priority_authority::PrincipalLookup,
) -> (
    crate::tenant_runner_cache::TenantRunnerCache,
    Arc<dyn crate::fleet_executor::FleetSecretResolverFactory>,
) {
    let admin_database = &core.admin_database;
    let tenant_database_cache = &core.graphs.tenant_database_cache;
    let graph_scheduler = &core.graphs.graph_scheduler;
    let unified_dal = &core.graphs.unified_dal;
    let agent_registry = &core.roster.agent_registry;
    let fleet_coordinator = &core.roster.fleet_coordinator;
    let delivery_wake = &core.substrate.delivery_wake;
    let substrate_shutdown_rx = &core.substrate.shutdown_rx;
    let default_executor = &core.plan.default_executor;
    let package_load_mode = core.plan.package_load_mode;
    let use_fleet = core.plan.use_fleet;
    let tenant_runner_cache_size = config.tenant_runner_cache_size;
    let reconcile_interval = config.reconcile_interval;
    let require_signatures = config.require_signatures;
    let verification_org_id = config.verification_org_id;
    let context_limits = config.context_limits;
    let fleet_task_time_limits = config.fleet_task_time_limits;
    let fleet_artifact_fetch_wait = config.fleet_artifact_fetch_wait;
    // CLOACINA-T-0862 / CLOACINA-T-0861 handoff: the concrete fleet secret resolver factory.
    // Activates the `FleetExecutor` secret seam so a `$secret`-referencing fleet
    // task actually resolves (it failed closed while the factory was `None`).
    // Built once and shared by the global + per-tenant fleet executors.
    let secret_resolver_factory: Arc<dyn crate::fleet_executor::FleetSecretResolverFactory> =
        Arc::new(crate::secrets::ServerFleetSecretResolverFactory::new(
            admin_database.clone(),
            tenant_database_cache.clone(),
        ));

    // CLOACINA-T-0634: per-tenant runner cache. Build it here (rather than inline
    // in the struct literal) so we can attach a fleet registrar — each per-tenant
    // runner needs its OWN FleetExecutor on its OWN dispatcher (tenant workflows
    // run on per-tenant runners, not the global one). The registrar builds a
    // tenant-scoped DAL + result handler (so status/context writes hit the
    // tenant's schema) and shares the process-global roster/coordinator/wake.
    let tenant_runner_cache = {
        let cache = crate::tenant_runner_cache::TenantRunnerCache::new(
            std::num::NonZeroUsize::new(tenant_runner_cache_size.max(1))
                .expect("max(1) is non-zero"),
            crate::runner_config_for_tenant_cache(
                reconcile_interval,
                default_executor,
                require_signatures,
                verification_org_id,
                // CLOACINA-T-1062: the trusted keys are in the admin schema.
                Some(admin_database.clone()),
                context_limits,
                package_load_mode,
            ),
        )
        // CLOACINA-T-0581 follow-up: per-tenant runners share the global graph
        // scheduler so their reconcilers can route packaged CGs. The scheduler
        // stores tenant_id per graph (CLOACINA-T-0579), so health-endpoint filtering
        // still works.
        .with_graph_scheduler(graph_scheduler.clone())
        .with_priority_lookup(priority_lookup.clone());
        if use_fleet {
            let reg_registry = agent_registry.clone();
            let reg_coordinator = fleet_coordinator.clone();
            let reg_wake = delivery_wake.clone();
            // CLOACINA-T-0781: the admin (public-schema) DAL for the global delivery
            // outbox — a tenant runner's WorkPackets enqueue here so the global
            // relay drains them and they reach the agents.
            let reg_outbox_dal = unified_dal.clone();
            let reg_secret_factory = secret_resolver_factory.clone();
            let reg_shutdown = substrate_shutdown_rx.clone();
            let registrar: crate::tenant_runner_cache::FleetRegistrar = Arc::new(
                move |runner: &cloacina::DefaultRunner| {
                    let dal = cloacina::dal::unified::DAL::new(runner.database().clone());
                    // CLOACINA-T-1077: the tenant's poll triggers poll on its
                    // agents. Set on every runner; only a package loaded from
                    // its metadata registers a trigger that uses it.
                    runner.set_poll_dispatcher(Arc::new(
                        crate::fleet_poll_dispatcher::FleetPollDispatcher::new(
                            dal.clone(),
                            reg_outbox_dal.clone(),
                            reg_registry.clone(),
                            reg_coordinator.clone(),
                            reg_wake.clone(),
                            crate::fleet_poll_dispatcher::poll_timeout(),
                        ),
                    ));
                    let result_handler = cloacina::executor::TaskResultHandler::new(
                        dal.clone(),
                        Arc::new(std::sync::atomic::AtomicU64::new(0)),
                        Arc::new(std::sync::atomic::AtomicU64::new(0)),
                        None,
                    )
                    .with_context_limits(context_limits);
                    let fleet_executor = crate::fleet_executor::FleetExecutor::new(
                        dal,
                        reg_outbox_dal.clone(),
                        reg_registry.clone(),
                        reg_coordinator.clone(),
                        reg_wake.clone(),
                        result_handler,
                        runner.runtime(),
                    )
                    .with_secret_resolver_factory(reg_secret_factory.clone())
                    .with_task_time_limits(fleet_task_time_limits)
                    .with_artifact_fetch_wait(fleet_artifact_fetch_wait);
                    // CLOACINA-T-1084: take over the tenant's fleet dispatches
                    // whose replica stopped. The cache stops the loop when it
                    // removes the runner (CLOACINA-T-1525).
                    let fleet_executor = Arc::new(fleet_executor);
                    let takeover_loop = fleet_executor.spawn_takeover_loop(reg_shutdown.clone());
                    if runner.register_executor("fleet", fleet_executor) {
                        info!(target: LOG_TARGET, "Fleet executor registered on per-tenant runner dispatcher");
                    } else {
                        warn!(target: LOG_TARGET,
                            "per-tenant runner has no dispatcher — fleet routing will \
                             not fire for this tenant"
                        );
                    }
                    takeover_loop
                },
            );
            cache.with_fleet_registrar(registrar)
        } else {
            cache
        }
    };
    (tenant_runner_cache, secret_resolver_factory)
}

/// Registers the fleet executor and the poll dispatcher on the runner of
/// `public`, when the default executor is the fleet.
pub(crate) fn register_global_executor(
    config: &ServerRunConfig,
    core: &Core,
    state: &AppState,
    secret_resolver_factory: &Arc<dyn crate::fleet_executor::FleetSecretResolverFactory>,
) {
    let unified_dal = &core.graphs.unified_dal;
    let agent_registry = &core.roster.agent_registry;
    let fleet_coordinator = &core.roster.fleet_coordinator;
    let delivery_wake = &core.substrate.delivery_wake;
    let substrate_shutdown_rx = &core.substrate.shutdown_rx;
    let use_fleet = core.plan.use_fleet;
    let context_limits = config.context_limits;
    let fleet_task_time_limits = config.fleet_task_time_limits;
    let fleet_artifact_fetch_wait = config.fleet_artifact_fetch_wait;
    // Fleet executor registration (COLLIERY-I-0113 / CLOACINA-T-0633, CLOACINA-T-0640). Only wired
    // up when the operator opts into the fleet via `--default-executor fleet`;
    // otherwise all work stays on the in-process thread executor and there's no
    // reason to build it. Build the FleetExecutor over the shared roster +
    // coordinator + substrate wake, and register it on the runner's dispatcher
    // under the "fleet" key. Result reconciliation flows through the shared
    // TaskResultHandler so a fleet-run task's status/retry/context writes are
    // identical to a thread run. `runner_id = None`: the fleet relies on
    // substrate at-least-once + reconciliation for dedup rather than the thread
    // executor's per-task runner claim.
    if use_fleet {
        // CLOACINA-T-1080: the global runner's own DAL is `public`'s pool,
        // as a tenant runner's is its tenant's; the outbox is the admin DAL.
        let public_dal = cloacina::dal::unified::DAL::new(state.runner.database().clone());
        let fleet_result_handler = cloacina::executor::TaskResultHandler::new(
            public_dal.clone(),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            None,
        )
        .with_context_limits(context_limits);
        let fleet_executor = crate::fleet_executor::FleetExecutor::new(
            public_dal.clone(),
            // The global outbox (CLOACINA-T-0781).
            unified_dal.clone(),
            agent_registry.clone(),
            fleet_coordinator.clone(),
            delivery_wake.clone(),
            fleet_result_handler,
            state.runner.runtime(),
        )
        // CLOACINA-T-0862: activate the secret resolver seam on the global executor.
        .with_secret_resolver_factory(secret_resolver_factory.clone())
        .with_task_time_limits(fleet_task_time_limits)
        .with_artifact_fetch_wait(fleet_artifact_fetch_wait);
        // CLOACINA-T-1084: take over the fleet dispatches of the admin schema
        // whose replica stopped.
        let fleet_executor = Arc::new(fleet_executor);
        fleet_executor.spawn_takeover_loop(substrate_shutdown_rx.clone());
        // CLOACINA-T-1077: the poll triggers of the global runner's packages
        // poll on the agents of their tenant.
        state.runner.set_poll_dispatcher(Arc::new(
            crate::fleet_poll_dispatcher::FleetPollDispatcher::new(
                public_dal.clone(),
                unified_dal.clone(),
                agent_registry.clone(),
                fleet_coordinator.clone(),
                delivery_wake.clone(),
                crate::fleet_poll_dispatcher::poll_timeout(),
            ),
        ));
        if state.runner.register_executor("fleet", fleet_executor) {
            info!(target: LOG_TARGET, "Fleet executor registered on dispatcher under key 'fleet'");
        } else {
            warn!(target: LOG_TARGET,
                "Fleet executor NOT registered — runner has no dispatcher \
                 (push-based execution disabled); fleet dispatch will not fire"
            );
        }
    }
}

/// Checks that the runner of `public` has the default executor.
///
/// # Errors
///
/// It gives an error that names the registered executors when the default
/// executor is not one of them.
pub(crate) fn check_default_executor(plan: &ExecutorPlan, state: &AppState) -> Result<()> {
    let default_executor = &plan.default_executor;
    let use_fleet = plan.use_fleet;
    // CLOACINA-T-0640: hard-match the configured default executor against the
    // registered executor keys. The thread runner always registers "default";
    // "fleet" is registered just above only when opted in. A typo'd key would
    // otherwise silently send ALL work to a nonexistent executor — every task
    // would dispatch-error and the server would look hung — so fail fast at boot
    // instead.
    if !state.runner.has_executor(default_executor) {
        let mut available = vec!["default"];
        if use_fleet && state.runner.has_executor("fleet") {
            available.push("fleet");
        }
        anyhow::bail!(
            "--default-executor '{default_executor}' is not a registered executor \
             (available: {}). Set a valid key via --default-executor / \
             CLOACINA_DEFAULT_EXECUTOR, or [server].default_executor in config.toml. \
             Use 'fleet' only with the execution-agent fleet deployed.",
            available.join(", ")
        );
    }
    Ok(())
}

/// Starts the fleet heartbeat sweeper. With reactors on agents, it also
/// makes the reactor assigner and gives it to the reactor host.
pub(crate) fn spawn_heartbeat_sweeper(config: &ServerRunConfig, core: &Core, state: &AppState) {
    let late_reactor_host = &core.plan.late_reactor_host;
    let unified_dal = &core.graphs.unified_dal;
    let tenant_database_cache = &core.graphs.tenant_database_cache;
    let agent_registry = &core.roster.agent_registry;
    let delivery_wake = &core.substrate.delivery_wake;
    let delivery_sink = &core.substrate.delivery_sink;
    let substrate_shutdown_rx = &core.substrate.shutdown_rx;
    let agent_heartbeat_interval_s = config.agent_heartbeat_interval_s;
    // Fleet heartbeat sweeper (COLLIERY-I-0113 / CLOACINA-T-0634). Periodically evicts
    // agents whose heartbeat has gone stale (so selection + `has_capacity()`
    // stop counting dead agents) AND reclaims their in-flight work by
    // re-targeting its delivery_outbox rows to a live agent (otherwise the
    // rows stay pinned to a dead recipient and spin on NoRoute). Shares the
    // substrate shutdown channel.
    //
    // CLOACINA-T-0916: eviction is a compare-and-set DELETE against the shared
    // `fleet_agents` table, so when several replicas sweep concurrently each
    // dead agent's reclaim is owned by exactly one of them; the reclaim
    // target is chosen from the DB-read live roster (any replica's agents are
    // eligible). Each tick also refreshes this replica's cached snapshot for
    // the sync `has_capacity()`/`metrics()` path. CLOACINA-T-1190: and it
    // closes the delivery socket of each agent connected to this replica that
    // has no roster row, so the agent registers again ([`fleet_sweep`]).
    {
        // CLOACINA-T-1317: the assigner of the graph runner. The sweep closes
        // a dead agent's reactor starts with it and places reactors.
        let sweep_reactors = late_reactor_host.as_ref().map(|host| {
            let assigner = Arc::new(crate::reactor_assigner::ReactorAssigner::new(
                unified_dal.clone(),
                Arc::new(ServerTenantDals::new(
                    tenant_database_cache.clone(),
                    state.database.clone(),
                )),
                agent_registry.clone(),
                delivery_wake.clone(),
            ));
            host.set(assigner.clone());
            assigner
        });
        let sweep_registry = agent_registry.clone();
        let sweep_dal = unified_dal.clone();
        let sweep_wake = delivery_wake.clone();
        let sweep_sink = delivery_sink.clone();
        let mut sweep_shutdown = substrate_shutdown_rx.clone();
        // Heartbeat interval the server advertises to agents = sweep cadence;
        // the eviction window (interval × misses, CLOACINA-T-0639) is baked into
        // the registry's liveness timeout. Clamped to >=1 so a 0 from the CLI
        // can't wedge the ticker.
        let beat = std::time::Duration::from_secs(agent_heartbeat_interval_s.max(1) as u64);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(beat);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        // CLOACINA-T-1190: the tick also closes the socket of
                        // an agent connected here that has no roster row.
                        crate::fleet_sweep::sweep_tick(
                            &sweep_registry,
                            &sweep_dal,
                            &sweep_wake,
                            &sweep_sink,
                            sweep_reactors.as_deref(),
                        )
                        .await;
                    }
                    res = sweep_shutdown.changed() => {
                        if res.is_err() || *sweep_shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        });
    }
}
