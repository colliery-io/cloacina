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
use std::sync::Arc;

use cloacina::database::Database;
use std::time::Duration;
use tracing::{info, warn};

use super::Core;
use crate::autoscaler::limit::StepLimit;
use crate::fleet_poll_dispatcher::PollFloor;
use crate::{AppState, TenantDatabaseCache};
use cloacina_service_dal::ServiceDal;

/// How long a replica goes without the fleet lock before it logs who holds the
/// lock (CLOACINA-T-1701). It logs this again each time that the period ends.
const LOCK_MISS_REPORT: Duration = Duration::from_secs(600);

/// The time limits of the steps of a tick (CLOACINA-T-1701), one for each
/// phase. The build pass has its own.
#[derive(Default)]
pub(crate) struct Limits {
    pub(crate) poll_floor: StepLimit,
    pub(crate) autoscale: StepLimit,
    pub(crate) reconcile: StepLimit,
}

/// What each tick of the fleet control loop reads. One for the life of the
/// loop.
pub(crate) struct ControlLoop {
    pub(crate) actuator: Arc<dyn crate::actuator::FleetActuator>,
    pub(crate) dal: cloacina::dal::unified::DAL,
    pub(crate) db: Database,
    pub(crate) registry: Arc<crate::agent_registry::AgentRegistry>,
    pub(crate) builds: crate::actuator::builds::BuildPass,
    pub(crate) poll_floor: bool,
    pub(crate) tenant_databases: Arc<TenantDatabaseCache>,
    pub(crate) scale_cfg: crate::autoscaler::ScaleConfig,
    pub(crate) autoscale_enabled: bool,
    pub(crate) default_max_agents: u32,
    pub(crate) limits: Limits,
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
        ))
        .with_waits(state.build_waits.clone());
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
            limits: Limits::default(),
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
            let mut last_led = tokio::time::Instant::now();
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        // Whole body is leader-gated: only the replica holding the
                        // advisory lock runs it; others skip this tick.
                        let led = crate::autoscaler::leader::with_fleet_leadership(&ctx.db, || {
                            control_tick(&ctx, &spare_timers)
                        })
                        .await;
                        if led.is_some() {
                            last_led = tokio::time::Instant::now();
                        } else if last_led.elapsed() >= LOCK_MISS_REPORT {
                            report_lock_miss(&ctx.db).await;
                            last_led = tokio::time::Instant::now();
                        }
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

/// Logs the database session that holds the fleet lock (CLOACINA-T-1701).
/// With two or more replicas, another replica can lead all the time. With one
/// replica, the line shows a session that keeps the lock.
async fn report_lock_miss(db: &Database) {
    let holder = crate::autoscaler::leader::fleet_lock_holder(db).await;
    warn!(target: LOG_TARGET,
        holder = holder.as_deref().unwrap_or("not known"),
        without_lock_s = LOCK_MISS_REPORT.as_secs(),
        "fleet control loop: this replica did not get the fleet lock; another replica runs the \
         loop, or a database session keeps the lock"
    );
}

/// One tick of the fleet control loop, on the leader: autoscale, reconcile,
/// then builds. A phase ends when some tenants in a row get no answer
/// (CLOACINA-T-1726). So the lock is free again also while the database or the
/// Kubernetes API is down.
pub(crate) async fn control_tick(ctx: &ControlLoop, spare_timers: &crate::autoscaler::SpareTimers) {
    let Some(poll_floor) = poll_floor(ctx).await else {
        return;
    };
    metrics::gauge!("cloacina_fleet_poll_floor_tenants").set(poll_floor.polls.len() as f64);

    // (a) AUTOSCALE (CLOACINA-T-1029) — each pool of each
    // tenant scales on its waiting work that does not fit,
    // and goes back to its min when idle.
    if ctx.autoscale_enabled {
        autoscale(ctx, &poll_floor, spare_timers).await;
    }

    // (b) RECONCILE — drive actual→desired for each tenant.
    let Some(desired) = desired_counts(ctx, &poll_floor).await else {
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
/// off. `None` when the read of the tenants fails: each tenant can have polls
/// then, so the tick changes no agent (CLOACINA-T-1726).
async fn poll_floor(ctx: &ControlLoop) -> Option<PollFloor> {
    if !ctx.poll_floor {
        return Some(PollFloor::default());
    }
    let reactors = crate::reactor_assigner::current();
    let floor = crate::fleet_poll_dispatcher::read_poll_floor(
        &ctx.db,
        &ctx.tenant_databases,
        &ctx.registry,
        reactors.as_deref(),
        &ctx.limits.poll_floor,
    );
    match floor.await {
        Ok(floor) => Some(floor),
        Err(e) => {
            warn!(target: LOG_TARGET, error = %e, "fleet: tenants with poll triggers or reactors could not be read; the tick ends and changes no agent");
            None
        }
    }
}

/// Runs one autoscale step over the whole live roster.
async fn autoscale(
    ctx: &ControlLoop,
    poll_floor: &PollFloor,
    spare_timers: &crate::autoscaler::SpareTimers,
) {
    // CLOACINA-T-0916: the DB-backed live roster — the
    // WHOLE fleet, not this replica's slice.
    let limit = &ctx.limits.autoscale;
    let live = ctx.registry.live_agents();
    let Some(live) = limit.run("autoscale: read the agents", live).await else {
        return;
    };
    match live {
        Ok(live) => {
            crate::autoscaler::step::run(crate::autoscaler::step::StepInputs {
                admin: &ctx.db,
                tenants: &ctx.tenant_databases,
                live: &live,
                poll_floor,
                default_max_agents: ctx.default_max_agents,
                cfg: &ctx.scale_cfg,
                spare: spare_timers,
                limit,
            })
            .await;
        }
        Err(e) => {
            warn!(target: LOG_TARGET, error = %e, "fleet autoscale: roster read failed; skipping autoscale step")
        }
    }
}

/// The wanted agent count of each tenant: the stored desired counts, each
/// tenant with stored agent pools, and the poll floor. A tenant whose polls
/// the loop could not read is not there: its agents stay. `None` when the read
/// of the desired counts fails, or a read gets no answer: the tick then skips
/// the reconcile and the builds.
async fn desired_counts(ctx: &ControlLoop, poll_floor: &PollFloor) -> Option<Vec<(String, u32)>> {
    let limit = &ctx.limits.reconcile;
    let counts = ctx.dal.agent_desired();
    let mut desired = match limit
        .run("reconcile: read the counts", counts.list_all())
        .await?
    {
        Ok(rows) => rows,
        Err(e) => {
            warn!(target: LOG_TARGET, error = %e, "fleet reconcile: failed to read desired counts; skipping reconcile step");
            return None;
        }
    };
    // CLOACINA-T-1021: a tenant with stored agent pools is
    // reconciled too, also with no desired count (0 agents
    // in `default`): its other pools run their own counts.
    let pools = ctx.dal.agent_pools();
    match limit
        .run("reconcile: read the pools", pools.list_tenants())
        .await?
    {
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
    desired.retain(|(tenant, _)| !poll_floor.unread.contains(tenant));
    // CLOACINA-T-1077: one agent at least for a tenant
    // with a poll trigger, also with no desired count.
    Some(crate::fleet_poll_dispatcher::apply_poll_floor(
        desired,
        &poll_floor.polls,
    ))
}

/// Moves the agents of each tenant toward its wanted count.
async fn actuate(ctx: &ControlLoop, mut desired: Vec<(String, u32)>) {
    let limit = &ctx.limits.reconcile;
    limit.start_pass(&mut desired, |(tenant, _)| tenant);
    for (tenant, want) in desired {
        let reconcile = ctx.actuator.reconcile(&tenant, want);
        let outcome = limit.run_tenant_call("reconcile", &tenant, reconcile).await;
        match outcome {
            None => {}
            Some(Ok(out)) if out.spawned > 0 || out.stopped > 0 => {
                info!(target: LOG_TARGET,
                    tenant = %tenant,
                    desired = want,
                    spawned = out.spawned,
                    stopped = out.stopped,
                    running = out.running,
                    "fleet reconcile: actuated tenant"
                );
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => warn!(target: LOG_TARGET,
                tenant = %tenant,
                desired = want,
                error = %e,
                "fleet reconcile: tenant reconcile failed"
            ),
        }
        if limit.gave_up() {
            break;
        }
    }
}
