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

//! The fleet control loop: autoscaling, reconciliation of the agents, and
//! the per-tenant builds, behind one leader lock.

use super::LOG_TARGET;
use std::collections::HashSet;
use std::sync::Arc;

use cloacina::database::Database;
use tracing::{info, warn};

use super::Core;
use crate::{AppState, TenantDatabaseCache};
use cloacina_service_dal::ServiceDal;

/// What each tick of the fleet control loop reads. One for the life of the
/// loop.
struct ControlLoop {
    actuator: Arc<dyn crate::actuator::FleetActuator>,
    dal: cloacina::dal::unified::DAL,
    db: Database,
    registry: Arc<crate::agent_registry::AgentRegistry>,
    builds: crate::actuator::builds::BuildPass,
    poll_floor: bool,
    tenant_databases: Arc<TenantDatabaseCache>,
    scale_cfg: crate::autoscaler::ScaleConfig,
    autoscale_enabled: bool,
    default_max_agents: u32,
}

/// Starts the fleet control loop when a fleet actuator is active. Each
/// replica runs the loop, and only the replica that holds the fleet advisory
/// lock runs a tick.
pub(crate) fn spawn_control_loop(core: &Core, state: &AppState) {
    // Fleet control loop (CLOACINA-T-0811). ONE leader-gated loop that does both
    // (a) back-pressure autoscaling — adjust each tenant's `desired_count` from
    // fleet utilization, clamped to `[floor, effective_limit]` — and (b)
    // reconciliation — drive actual→desired via the actuator. This SUPERSEDES the
    // standalone CLOACINA-T-0810 reconcile loop (and resolves its leader-election TODO):
    // both steps now run behind a single Postgres advisory lock so two replicas
    // never scale/actuate concurrently (NFR-003).
    //
    // Spawned ONLY when an actuator is active (kind != "none"); the NoopActuator
    // path leaves it off entirely. Every replica runs the loop, but the whole
    // body executes only on the leader for each tick (the rest skip). Cadence is
    // `CLOACINA_AUTOSCALE_INTERVAL_S` (default 30); the old
    // `CLOACINA_RECONCILE_INTERVAL_S` no longer applies.
    //
    // `CLOACINA_AUTOSCALE` (default on when an actuator is active) is a
    // kill-switch for ONLY the autoscale step — reconciliation keeps running so
    // operators can drive `desired_count` by hand (provision API) while the
    // autoscaler is disabled.
    let fleet_actuator = &state.fleet_actuator;
    if fleet_actuator.kind() != "none" {
        // CLOACINA-T-1409: the build pass, with the build rows of each
        // tenant. One for the life of the loop: it removes the compilers of
        // an older server once.
        let builds = crate::actuator::builds::BuildPass::new(std::sync::Arc::new(
            crate::actuator::builds::DalBuildRows::new(
                state.database.clone(),
                state.tenant_databases.clone(),
            ),
        ));
        let mut loop_shutdown = core.substrate.shutdown_rx.clone();
        let scale_cfg = crate::autoscaler::ScaleConfig::from_env();
        let autoscale_enabled = std::env::var("CLOACINA_AUTOSCALE")
            .ok()
            .map(|v| {
                !matches!(
                    v.to_ascii_lowercase().as_str(),
                    "0" | "false" | "off" | "no"
                )
            })
            .unwrap_or(true);
        let tick = scale_cfg.interval;
        // CLOACINA-T-1029: a task for a pool at zero agents goes through to
        // the wait, where the autoscaler sees it.
        crate::fleet_executor::set_autoscaled_agents(autoscale_enabled);
        info!(target: LOG_TARGET,
            actuator = %fleet_actuator.kind(),
            interval_s = tick.as_secs(),
            autoscale_enabled,
            idle_s = scale_cfg.idle.as_secs(),
            cooldown_s = scale_cfg.cooldown.as_secs(),
            floor = scale_cfg.floor,
            "fleet control loop started (leader-gated)"
        );
        let ctx = ControlLoop {
            actuator: fleet_actuator.clone(),
            dal: core.graphs.unified_dal.clone(),
            db: state.database.clone(),
            registry: core.roster.agent_registry.clone(),
            builds,
            // CLOACINA-T-1077, CLOACINA-A-0024: with packages loaded from their
            // metadata, a poll trigger and a reactor run on the tenant's agents,
            // so such a tenant keeps one.
            poll_floor: core.plan.package_load_mode
                == cloacina::registry::PackageLoadMode::MetadataOnly,
            tenant_databases: state.tenant_databases.clone(),
            scale_cfg,
            autoscale_enabled,
            default_max_agents: state.default_max_agents,
        };
        tokio::spawn(async move {
            // The autoscaler's state (idle time, last scale-down) lives in the
            // DB (`agent_pool_scale`), not in a per-replica in-memory map:
            // leadership rotates per tick, so the rules hold whichever replica
            // leads (CLOACINA-A-0008 refinement).
            // CLOACINA-T-1145: the spare timers of the pools are the one part
            // in this replica's memory; a replica that did not lead for a
            // while starts them again (later, never sooner).
            let spare_timers = crate::autoscaler::SpareTimers::default();
            let mut ticker = tokio::time::interval(tick);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        // Whole body is leader-gated: only the replica holding the
                        // advisory lock runs it; others skip this tick.
                        crate::autoscaler::leader::with_fleet_leadership(&ctx.db, || {
                            control_tick(&ctx, &spare_timers)
                        })
                        .await;
                    }
                    res = loop_shutdown.changed() => {
                        if res.is_err() || *loop_shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        });
    }
}

/// One tick of the fleet control loop, on the leader: autoscale, reconcile,
/// then builds.
async fn control_tick(ctx: &ControlLoop, spare_timers: &crate::autoscaler::SpareTimers) {
    let poll_tenants = poll_floor_tenants(ctx).await;
    metrics::gauge!("cloacina_fleet_poll_floor_tenants").set(poll_tenants.len() as f64);

    // (a) AUTOSCALE (CLOACINA-T-1029) — each pool of each
    // tenant scales on its waiting work that does not fit,
    // and goes back to its min when idle.
    if ctx.autoscale_enabled {
        autoscale(ctx, &poll_tenants, spare_timers).await;
    }

    // (b) RECONCILE — drive actual→desired for each tenant.
    let Some(desired) = desired_counts(ctx, &poll_tenants).await else {
        return;
    };
    actuate(ctx, desired).await;

    // (c) BUILDS (CLOACINA-T-1409) — end the builds
    // that ended, and start a build for each pending
    // row under the caps. After the agents, so their
    // namespace and policy exist.
    ctx.builds.run(ctx.actuator.as_ref()).await;
}

/// The tenants that keep one agent for their poll triggers and their
/// reactors (CLOACINA-T-1077, CLOACINA-A-0024). Empty when the poll floor is
/// off, or when the read of the tenants fails.
async fn poll_floor_tenants(ctx: &ControlLoop) -> HashSet<String> {
    if !ctx.poll_floor {
        return HashSet::new();
    }
    match crate::fleet_poll_dispatcher::tenants_with_polls(&ctx.db, &ctx.tenant_databases).await {
        Ok(t) => t,
        Err(e) => {
            warn!(target: LOG_TARGET, error = %e, "fleet: tenants with poll triggers or reactors could not be read; no poll floor this tick");
            HashSet::new()
        }
    }
}

/// Runs one autoscale step over the whole live roster.
async fn autoscale(
    ctx: &ControlLoop,
    poll_tenants: &HashSet<String>,
    spare_timers: &crate::autoscaler::SpareTimers,
) {
    // CLOACINA-T-0916: the DB-backed live roster — the
    // WHOLE fleet, not this replica's slice.
    match ctx.registry.live_agents().await {
        Ok(live) => {
            crate::autoscaler::step::run(crate::autoscaler::step::StepInputs {
                admin: &ctx.db,
                tenants: &ctx.tenant_databases,
                live: &live,
                poll_tenants,
                default_max_agents: ctx.default_max_agents,
                cfg: &ctx.scale_cfg,
                spare: spare_timers,
            })
            .await;
        }
        Err(e) => {
            warn!(target: LOG_TARGET, error = %e, "fleet autoscale: roster read failed; skipping autoscale step")
        }
    }
}

/// The wanted agent count of each tenant: the stored desired counts, each
/// tenant with stored agent pools, and the poll floor. `None` when the read
/// of the desired counts fails: the tick then skips the reconcile and the
/// builds.
async fn desired_counts(
    ctx: &ControlLoop,
    poll_tenants: &HashSet<String>,
) -> Option<Vec<(String, u32)>> {
    let mut desired = match ctx.dal.agent_desired().list_all().await {
        Ok(rows) => rows,
        Err(e) => {
            warn!(target: LOG_TARGET, error = %e, "fleet reconcile: failed to read desired counts; skipping reconcile step");
            return None;
        }
    };
    // CLOACINA-T-1021: a tenant with stored agent pools is
    // reconciled too, also with no desired count (0 agents
    // in `default`): its other pools run their own counts.
    match ctx.dal.agent_pools().list_tenants().await {
        Ok(pool_tenants) => {
            for tenant in pool_tenants {
                if !desired.iter().any(|(t, _)| *t == tenant) {
                    desired.push((tenant, 0));
                }
            }
        }
        Err(e) => {
            warn!(target: LOG_TARGET, error = %e, "fleet reconcile: failed to read agent pool tenants")
        }
    }
    // CLOACINA-T-1077: one agent at least for a tenant
    // with a poll trigger, also with no desired count.
    Some(crate::fleet_poll_dispatcher::apply_poll_floor(
        desired,
        poll_tenants,
    ))
}

/// Moves the agents of each tenant toward its wanted count.
async fn actuate(ctx: &ControlLoop, desired: Vec<(String, u32)>) {
    for (tenant, want) in desired {
        match ctx.actuator.reconcile(&tenant, want).await {
            Ok(out) if out.spawned > 0 || out.stopped > 0 => {
                info!(target: LOG_TARGET,
                    tenant = %tenant,
                    desired = want,
                    spawned = out.spawned,
                    stopped = out.stopped,
                    running = out.running,
                    "fleet reconcile: actuated tenant"
                );
            }
            Ok(_) => {}
            Err(e) => warn!(target: LOG_TARGET,
                tenant = %tenant,
                desired = want,
                error = %e,
                "fleet reconcile: tenant reconcile failed"
            ),
        }
    }
}
