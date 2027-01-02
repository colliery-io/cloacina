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

//! The autoscale step of the fleet control loop (CLOACINA-T-1029). It reads
//! the pools, agents, placements and waiting work of each tenant. It decides
//! the count of each pool with `decide_pool`, writes the count, and
//! sets the pool gauges.
//!
//! It runs only on the fleet leader (CLOACINA-A-0008). The actuator reads the
//! counts that it writes: `agent_desired_counts` for `default`, and
//! `agent_pool_scale` for the other pools.

use std::collections::HashSet;

use cloacina::dal::DAL;
use cloacina::dal::unified::task_execution::{FleetPlacement, WaitingDemand};
use cloacina::database::Database;
use cloacina_api_types::{AgentPoolSettings, DEFAULT_AGENT_POOL, agent_pool_of};
use cloacina_service_dal::FleetAgent;
#[cfg(feature = "postgres")]
use cloacina_service_dal::PoolScaleState;
use tracing::{info, warn};

use super::{
    AgentSize, DemandGroup, PoolDecision, PoolView, Room, ScaleConfig, SpareTimers, TaskSize,
    decide_pool, pack_waiting,
};
use crate::agent_registry::{AgentLoad, fleet_load, free_slots};
use crate::fleet_poll_dispatcher::PollFloor;
use cloacina_service_dal::ServiceDal;

/// The slots of an agent whose pool sets no `max_concurrency`: the default of
/// the agent (`--max-concurrency`).
const AGENT_DEFAULT_SLOTS: u32 = 4;

/// The size of one new agent of a pool. It is what a live agent of the pool
/// reports. With no live agent, it comes from the settings of the pool. These
/// are its totals, its memory less the default share of the agent, and its
/// slots.
pub(crate) fn pool_agent_size(settings: &AgentPoolSettings, live: &[&FleetAgent]) -> AgentSize {
    if let Some(agent) = live.first() {
        return AgentSize {
            slots: agent.max_concurrency,
            cpu_millis: agent.cpu_millis,
            memory_bytes: agent.memory_bytes,
        };
    }
    let (cpu, memory) = crate::actuator::settings::pool_agent_totals(settings);
    AgentSize {
        slots: settings.max_concurrency.unwrap_or(AGENT_DEFAULT_SLOTS),
        cpu_millis: cpu.and_then(|c| cloacina_api_types::parse_cpu_millis(&c).ok()),
        memory_bytes: memory
            .and_then(|m| cloacina_api_types::parse_memory_bytes(&m).ok())
            .map(|m| m.saturating_sub(cloacina_api_types::DEFAULT_AGENT_RESERVED_MEMORY_BYTES)),
    }
}

/// The free room of a live agent.
fn room_of(agent: &FleetAgent, load: &AgentLoad) -> Room {
    let size = AgentSize {
        slots: agent.max_concurrency,
        cpu_millis: agent.cpu_millis,
        memory_bytes: agent.memory_bytes,
    };
    Room {
        size,
        free_slots: free_slots(agent, load),
        free_cpu_millis: agent.cpu_millis.map(|t| t.saturating_sub(load.cpu_millis)),
        free_memory_bytes: agent
            .memory_bytes
            .map(|t| t.saturating_sub(load.memory_bytes)),
    }
}

/// The state of one pool now: the inputs of [`decide_pool`] that come from its
/// agents and its work, and the values of its gauges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PoolNow {
    pub live: u32,
    pub needed: u32,
    pub busy: bool,
    pub waiting: u64,
    pub unplaceable: u64,
    pub cpu_requested_millis: u64,
    pub cpu_offered_millis: u64,
    pub memory_requested_bytes: u64,
    pub memory_offered_bytes: u64,
    /// Live agents with no task in flight and none placed (CLOACINA-T-1145).
    pub idle: u32,
    /// Waiting tasks that fit nowhere, also with the agents that the pool can
    /// still get. The max of the pool holds them back
    /// ([`super::Packing::over_max`], CLOACINA-T-1167).
    pub over_max: u64,
}

/// Why the waiting tasks of a pool wait when the autoscaler holds back a
/// scale-up (CLOACINA-T-1167). Some tasks fit nowhere, also with each agent
/// that the pool can still get (`over_max`). The agent limit of the tenant
/// limits the pool `default` (`tenant_agent_limit`). Its `max_agents` limits
/// another pool (`pool_at_max`). `None`: the autoscaler holds nothing back. Pure.
pub(crate) fn held_back_reason(
    tenant: &str,
    pool: &str,
    max: u32,
    over_max: u64,
) -> Option<cloacina_api_types::TaskWaitReason> {
    use cloacina_api_types::TaskWaitReason as Why;
    if over_max == 0 {
        return None;
    }
    Some(if pool == DEFAULT_AGENT_POOL {
        Why::new(
            Why::TENANT_AGENT_LIMIT,
            format!(
                "tenant {tenant} is at its agent limit of {max}: the autoscaler adds no agent to \
                 pool {pool} for the tasks that wait; the task runs when an agent has room, or \
                 when the limit is raised"
            ),
        )
    } else {
        Why::new(
            Why::POOL_AT_MAX,
            format!(
                "pool {pool} of tenant {tenant} is at its max of {max} agent(s): the autoscaler \
                 adds no agent for the tasks that wait; the task runs when an agent has room, \
                 or when the pool's max_agents is raised"
            ),
        )
    })
}

impl PoolNow {
    /// A spare agent (CLOACINA-T-1145): work in flight, an idle agent, and
    /// nothing waiting that needs one. Only work that no agent of the pool can
    /// hold can wait, or none.
    pub fn spare(&self) -> bool {
        self.busy && self.idle > 0 && self.needed == 0 && self.waiting <= self.unplaceable
    }
}

/// Calculates [`PoolNow`] for one pool of a tenant. Pure.
///
/// `max_new`: how many agents the pool can still get (its max less its live
/// agents).
pub(crate) fn pool_now(
    pool: &str,
    settings: &AgentPoolSettings,
    tenant_live: &[FleetAgent],
    placements: &[FleetPlacement],
    demand: &[WaitingDemand],
    max_new: u32,
) -> PoolNow {
    let live: Vec<&FleetAgent> = tenant_live
        .iter()
        .filter(|a| agent_pool_of(&a.capabilities) == pool)
        .collect();
    let live_owned: Vec<FleetAgent> = live.iter().map(|a| (*a).clone()).collect();
    let load = fleet_load(&live_owned, placements);
    let rooms: Vec<Room> = live
        .iter()
        .map(|a| room_of(a, &load.get(&a.agent_id).copied().unwrap_or_default()))
        .collect();
    let size = pool_agent_size(settings, &live);
    let groups: Vec<DemandGroup> = demand
        .iter()
        .filter(|d| d.pool == pool)
        .map(|d| DemandGroup {
            size: TaskSize {
                cpu_millis: d.cpu_request_millis,
                memory_bytes: d.memory_request_bytes,
            },
            count: d.count,
        })
        .collect();
    let packing = pack_waiting(&rooms, size, &groups, max_new);
    let waiting: u64 = groups.iter().map(|g| g.count).sum();
    let in_flight = live.iter().any(|a| a.in_flight > 0) || load.values().any(|l| l.tasks > 0);
    let idle = live
        .iter()
        .filter(|a| a.in_flight == 0 && load.get(&a.agent_id).is_none_or(|l| l.tasks == 0))
        .count() as u32;

    // Requested: what is in flight and what waits, each as it counts on an
    // agent of the pool's size. Offered: the totals of the live agents.
    let empty = Room::empty(size);
    let charge = |task: &TaskSize| {
        (
            crate::agent_registry::charge(task.cpu_millis, empty.size.cpu_millis, size.slots),
            crate::agent_registry::charge(task.memory_bytes, empty.size.memory_bytes, size.slots),
        )
    };
    let (mut cpu_req, mut mem_req) = load.values().fold((0u64, 0u64), |(c, m), l| {
        (c + l.cpu_millis, m + l.memory_bytes)
    });
    for g in &groups {
        let (c, m) = charge(&g.size);
        cpu_req = cpu_req.saturating_add(c.saturating_mul(g.count));
        mem_req = mem_req.saturating_add(m.saturating_mul(g.count));
    }
    PoolNow {
        live: live.len() as u32,
        needed: packing.agents_needed,
        busy: in_flight || waiting > packing.unplaceable,
        waiting,
        unplaceable: packing.unplaceable,
        cpu_requested_millis: cpu_req,
        cpu_offered_millis: live.iter().filter_map(|a| a.cpu_millis).sum(),
        memory_requested_bytes: mem_req,
        memory_offered_bytes: live.iter().filter_map(|a| a.memory_bytes).sum(),
        idle,
        over_max: packing.over_max,
    }
}

/// The `[min, max]` and the stored count of a pool other than `default`. With
/// no `min_agents`, the pool keeps its count at `max_agents`, as before the
/// autoscaler.
pub(crate) fn other_pool_bounds(
    settings: &AgentPoolSettings,
    stored: Option<u32>,
) -> (u32, u32, u32) {
    let max = settings.max_agents.unwrap_or(0);
    let min = settings.min_agents.unwrap_or(max).min(max);
    (min, max, stored.unwrap_or(min).clamp(min, max))
}

/// What the step needs from the rest of the server.
pub struct StepInputs<'a> {
    /// The admin (public schema) database.
    pub admin: &'a Database,
    /// The databases of the tenant schemas.
    pub tenants: &'a crate::tenant_databases::TenantDatabaseCache,
    /// The live agents of all tenants.
    pub live: &'a [FleetAgent],
    /// The tenants with a poll trigger or a reactor, and the tenants that the
    /// step leaves alone. See
    /// [`crate::fleet_poll_dispatcher::read_poll_floor`].
    pub poll_floor: &'a PollFloor,
    /// The agent limit of a tenant that has no limit of its own.
    pub default_max_agents: u32,
    /// The settings of the autoscaler.
    pub cfg: &'a ScaleConfig,
    /// The spare timers of the pools (CLOACINA-T-1145), in the memory of this
    /// replica.
    pub spare: &'a SpareTimers,
    /// The time limit of the work for one tenant (CLOACINA-T-1701).
    pub limit: &'a super::limit::StepLimit,
}

/// Runs the autoscale step for each tenant and for each pool of the tenant.
///
/// # Decisions
///
/// For each pool, `decide_pool` gives one decision. The step does this for
/// each decision:
///
/// - Scale up (`PoolDecision::Up`): the count is below the min of the pool,
///   or waiting work needs more agents. The step writes the higher count. Work
///   must not wait when the pool can get an agent for it.
/// - Hold (`PoolDecision::Hold`): the step writes no count. The max holds
///   back more agents, or the pool has work and no spare agent, or the idle
///   time or the cooldown is not over.
/// - Step down (`PoolDecision::StepDown`): the pool has work, and one agent
///   was spare for the idle time. A spare agent costs resources and does no
///   work. Before the write, the step reads the placements and the waiting
///   work again. It lowers the count by one only when the same agent is still
///   idle and no waiting task needs it.
/// - Scale down (`PoolDecision::Down`): the pool was idle for the idle time.
///   Before the write, the step reads the work again. A task that the fleet
///   placed since the first read keeps the count. Else the pool goes to its
///   min.
///
/// A step-down and a scale-down occur only when the cooldown since the last
/// scale-down is over. Thus a pool does not go down on each tick.
///
/// The step also does these writes for each pool, before the decision:
///
/// - It sets the gauges of the pool.
/// - The max of a pool can hold back waiting tasks. For the pool `default`,
///   the agent limit of the tenant is the max. Then the step writes the
///   reason on these tasks (`pool_at_max` or `tenant_agent_limit`). Else, when
///   tasks wait, it clears that reason.
/// - It writes the idle time of the pool when the time changes. It does not
///   write it for a pool at its min with no idle time: that pool has nothing
///   to do.
/// - It keeps the idle agents and the busy agents of the pool in memory, for
///   the actuator ([`super::removal`]).
///
/// # Bounds
///
/// The pool `default` has the agent limit of the tenant as its max. Its min is
/// the floor ([`ScaleConfig::floor`]), and at least 1 for a tenant with poll
/// triggers or reactors. The min holds also when the limit is below it. While no
/// live agent is of the right platform for a reactor or a poll, the min is one more
/// ([`crate::fleet_poll_dispatcher::default_pool_bounds`]).
/// Another pool has its own `min_agents` and `max_agents`
/// (`other_pool_bounds`).
///
/// # Invariants
///
/// - A scale-up never goes above the max of the pool. A scale-down never goes
///   below its min.
/// - The step lowers a count only after a second read of the work.
/// - The count of `default` is in `agent_desired_counts`. The count of another
///   pool is in `agent_pool_scale`. The actuator reads these counts.
/// - The step reads the stored state of the pools once, before the first
///   tenant.
///
/// # Errors
///
/// The step gives no error. It logs each error as a warning, and then:
///
/// - It stops and writes nothing when it cannot read the tenant schemas, the
///   state of the pools or the desired counts.
/// - It skips a tenant when it cannot read the database, the pools, the
///   waiting work or the placements of that tenant. The other tenants go on.
/// - It skips the pool `default` when it cannot read the agent limit of the
///   tenant.
/// - It skips a tenant whose polls the loop could not read
///   ([`PollFloor::unread`]).
/// - It ends the work for a tenant that gets no answer in the limit
///   (CLOACINA-T-1701). The other tenants go on. When some tenants in a row
///   get no answer, the step ends (CLOACINA-T-1726).
/// - It skips a write that fails. The next tick tries again.
/// - It keeps the count when the second read before a step-down or a
///   scale-down fails.
///
/// # Locking
///
/// The step takes no database lock. Only the fleet leader must run it: the
/// control loop holds the fleet advisory lock for the tick
/// (CLOACINA-A-0008).
///
/// The idle time and the time of the last scale-down come from the clock of
/// the database. Thus the cooldown holds when the leader changes between
/// replicas. The spare timers are in the memory of this replica.
///
/// The step locks their mutex and the mutex of the removal plan for
/// one short update each, never across an `await`. Each write is one
/// statement with no transaction. The second read before a scale-down makes
/// a race with a new placement less likely, but it does not stop it.
#[cfg(feature = "postgres")]
pub async fn run(inputs: StepInputs<'_>) {
    let admin_dal = DAL::new(inputs.admin.clone());
    let rows = read_fleet_rows(inputs.admin, &admin_dal);
    let Some(Some(mut fleet)) = inputs.limit.run("autoscale: read the pools", rows).await else {
        return;
    };
    let limit = inputs.limit;
    fleet
        .tenants
        .retain(|t| !inputs.poll_floor.unread.contains(t));
    limit.start_pass(&mut fleet.tenants, |t| t);
    let ctx = StepContext {
        inputs: &inputs,
        admin_dal,
        now: chrono::Utc::now().naive_utc(),
    };
    for tenant in &fleet.tenants {
        limit
            .run_tenant("autoscale", tenant, scale_tenant(&ctx, &fleet, tenant))
            .await;
        if limit.gave_up() {
            break;
        }
    }
}

/// What the step reads one time for the whole fleet, before the first tenant.
#[cfg(feature = "postgres")]
struct FleetRows {
    /// The tenant schemas, and `public` last.
    tenants: Vec<String>,
    /// The stored state of each pool.
    stored: Vec<PoolScaleState>,
    /// The desired count of the pool `default` of each tenant.
    desired: Vec<(String, u32)>,
}

/// What each tenant of one step shares.
#[cfg(feature = "postgres")]
struct StepContext<'a> {
    inputs: &'a StepInputs<'a>,
    admin_dal: DAL,
    /// The clock of this tick.
    now: chrono::NaiveDateTime,
}

/// What the step reads for one tenant.
#[cfg(feature = "postgres")]
struct TenantWork {
    dal: DAL,
    pools: Vec<(String, AgentPoolSettings)>,
    demand: Vec<WaitingDemand>,
    placements: Vec<FleetPlacement>,
    /// The live agents of the tenant.
    live: Vec<FleetAgent>,
}

/// One pool on this tick, after the decision.
#[cfg(feature = "postgres")]
struct PoolTarget<'a> {
    tenant: &'a str,
    pool: &'a str,
    settings: &'a AgentPoolSettings,
    work: &'a TenantWork,
    /// The stored count.
    desired: u32,
    max: u32,
    now: PoolNow,
    /// How long the removal plan of the pool is valid.
    ttl: std::time::Duration,
}

/// Reads the tenant schemas, the state of the pools and the desired counts.
/// Adds `public` to the tenants. `None` when a read fails: the step then
/// writes nothing.
#[cfg(feature = "postgres")]
async fn read_fleet_rows(admin: &Database, admin_dal: &DAL) -> Option<FleetRows> {
    let tenants = read_tenants(admin).await?;
    let stored = match admin_dal.agent_pool_scale().list_all().await {
        Ok(rows) => rows,
        Err(e) => {
            warn!(error = %e, "fleet autoscale: pool state could not be read; skipping the step");
            return None;
        }
    };
    let desired = match admin_dal.agent_desired().list_all().await {
        Ok(rows) => rows,
        Err(e) => {
            warn!(error = %e, "fleet autoscale: desired counts could not be read; skipping the step");
            return None;
        }
    };
    Some(FleetRows {
        tenants,
        stored,
        desired,
    })
}

/// Reads the tenant schemas, and adds `public`. `None` when the read fails.
#[cfg(feature = "postgres")]
async fn read_tenants(admin: &Database) -> Option<Vec<String>> {
    let mut tenants: Vec<String> = match cloacina::database::DatabaseAdmin::new(admin.clone())
        .list_tenant_schemas()
        .await
    {
        Ok(t) => t,
        Err(e) => {
            warn!(error = %e, "fleet autoscale: tenant schemas could not be read; skipping the step");
            return None;
        }
    };
    tenants.push("public".to_string());
    Some(tenants)
}

/// Reads the work of one tenant, and scales each of its pools.
#[cfg(feature = "postgres")]
async fn scale_tenant(ctx: &StepContext<'_>, fleet: &FleetRows, tenant: &str) {
    let Some(work) = read_tenant(ctx.inputs, tenant).await else {
        return;
    };
    for (pool, settings) in &work.pools {
        scale_pool(ctx, fleet, &work, tenant, pool, settings).await;
    }
}

/// Reads the database, the pools, the waiting work and the placements of one
/// tenant. `None` when a read fails: the step then skips the tenant.
#[cfg(feature = "postgres")]
async fn read_tenant(inputs: &StepInputs<'_>, tenant: &str) -> Option<TenantWork> {
    let db = match inputs.tenants.resolve(tenant, inputs.admin).await {
        Ok(db) => db,
        Err(e) => {
            warn!(tenant = %tenant, error = %e, "fleet autoscale: no database for the tenant; skipped");
            return None;
        }
    };
    let dal = DAL::new(db);
    let pools = match crate::actuator::settings::load_pools(inputs.admin, tenant).await {
        Ok(p) => p,
        Err(e) => {
            warn!(tenant = %tenant, error = %e, "fleet autoscale: pools could not be read; skipped");
            return None;
        }
    };
    let (demand, placements) = read_tenant_work(&dal, tenant).await?;
    let live: Vec<FleetAgent> = inputs
        .live
        .iter()
        .filter(|a| a.tenant_id.as_deref() == Some(tenant))
        .cloned()
        .map(|mut agent| {
            // CLOACINA-T-1795, CLOACINA-T-1878: these agents are not idle, also
            // when the last heartbeat says so. Else a scale-down removes them.
            if inputs.poll_floor.busy_agents.contains(&agent.agent_id) {
                agent.in_flight = agent.in_flight.max(1);
            }
            agent
        })
        .collect();
    Some(TenantWork {
        dal,
        pools,
        demand,
        placements,
        live,
    })
}

/// Reads the waiting work and the placements of one tenant. `None` when a
/// read fails.
#[cfg(feature = "postgres")]
async fn read_tenant_work(
    dal: &DAL,
    tenant: &str,
) -> Option<(Vec<WaitingDemand>, Vec<FleetPlacement>)> {
    let demand = match dal.task_execution().waiting_demand_by_pool().await {
        Ok(d) => d,
        Err(e) => {
            warn!(tenant = %tenant, error = %e, "fleet autoscale: waiting work could not be read; skipped");
            return None;
        }
    };
    let placements = match dal.task_execution().fleet_placements().await {
        Ok(p) => p,
        Err(e) => {
            warn!(tenant = %tenant, error = %e, "fleet autoscale: placements could not be read; skipped");
            return None;
        }
    };
    Some((demand, placements))
}

/// Decides the count of one pool, and writes the decision.
#[cfg(feature = "postgres")]
async fn scale_pool(
    ctx: &StepContext<'_>,
    fleet: &FleetRows,
    work: &TenantWork,
    tenant: &str,
    pool: &str,
    settings: &AgentPoolSettings,
) {
    let state = fleet
        .stored
        .iter()
        .find(|s| s.tenant_id == tenant && s.pool == pool);
    let Some((min, max, desired)) = pool_bounds(ctx, fleet, tenant, pool, settings, state).await
    else {
        return;
    };
    let live_count = work
        .live
        .iter()
        .filter(|a| agent_pool_of(&a.capabilities) == pool)
        .count() as u32;
    let now_view = pool_now(
        pool,
        settings,
        &work.live,
        &work.placements,
        &work.demand,
        max.saturating_sub(live_count),
    );
    // CLOACINA-T-1145: which agents go first if the count is lowered,
    // for the actuator that reconciles right after this step.
    let agents = super::removal::PoolAgents::of(pool, &work.live, &work.placements);
    let ttl = ctx.inputs.cfg.interval.saturating_mul(2);
    super::removal::set_pool_agents(tenant, pool, agents.clone(), ttl);
    let view = PoolView {
        desired,
        live: now_view.live,
        min,
        max,
        needed: now_view.needed,
        busy: now_view.busy,
        idle_since: state.and_then(|s| s.idle_since),
        last_scaled_down_at: state.and_then(|s| s.last_scaled_down_at),
        spare_since: ctx
            .inputs
            .spare
            .observe(tenant, pool, now_view.spare(), ctx.now, ttl),
    };
    let decision = decide_pool(&view, ctx.now, ctx.inputs.cfg);
    set_gauges(tenant, pool, &now_view, &view, decision);

    let target = PoolTarget {
        tenant,
        pool,
        settings,
        work,
        desired,
        max,
        now: now_view,
        ttl,
    };
    write_held_back(&target).await;
    write_idle(ctx, &target, &view, min).await;
    match decision {
        PoolDecision::Hold => {}
        PoolDecision::Up(to) => scale_up(ctx, &target, to).await,
        PoolDecision::StepDown(to) => step_down(ctx, &target, &agents, to).await,
        PoolDecision::Down(to) => scale_down(ctx, &target, to).await,
    }
}

/// The `[min, max]` and the stored count of one pool. For `default`, it reads
/// the agent limit of the tenant. `None` when that read fails: the step then
/// skips the pool.
#[cfg(feature = "postgres")]
async fn pool_bounds(
    ctx: &StepContext<'_>,
    fleet: &FleetRows,
    tenant: &str,
    pool: &str,
    settings: &AgentPoolSettings,
    state: Option<&PoolScaleState>,
) -> Option<(u32, u32, u32)> {
    if pool != DEFAULT_AGENT_POOL {
        return Some(other_pool_bounds(
            settings,
            state.and_then(|s| s.desired_count),
        ));
    }
    let limit = match ctx
        .admin_dal
        .agent_limits()
        .effective_limit(tenant, ctx.inputs.default_max_agents)
        .await
    {
        Ok(l) => l,
        Err(e) => {
            warn!(tenant = %tenant, error = %e, "fleet autoscale: the tenant limit could not be read; skipped");
            return None;
        }
    };
    let poll_floor = ctx.inputs.poll_floor;
    let (min, max) = crate::fleet_poll_dispatcher::default_pool_bounds(
        crate::fleet_poll_dispatcher::tenant_floor(
            ctx.inputs.cfg.floor,
            poll_floor.polls.contains(tenant),
        ),
        limit,
        poll_floor.wrong_platform.contains(tenant),
    );
    let desired = fleet
        .desired
        .iter()
        .find(|(t, _)| *t == tenant)
        .map(|(_, d)| *d)
        .unwrap_or(0);
    Some((min, max, desired))
}

/// CLOACINA-T-1167: writes on the waiting tasks of the pool why they wait,
/// when the max of the pool holds back a scale-up. When the max holds back
/// nothing, it clears that reason. Each write changes only the rows whose
/// reason changes. The step writes nothing for a pool with no waiting task.
#[cfg(feature = "postgres")]
async fn write_held_back(target: &PoolTarget<'_>) {
    let PoolTarget {
        tenant, pool, work, ..
    } = target;
    if let Some(why) = held_back_reason(tenant, pool, target.max, target.now.over_max) {
        if let Err(e) = work
            .dal
            .task_execution()
            .hold_back_waiting_tasks(pool, &why)
            .await
        {
            warn!(tenant = %tenant, pool = %pool, error = %e, "fleet autoscale: wait reason of held-back tasks not written");
        }
    } else if target.now.waiting > 0
        && let Err(e) = work
            .dal
            .task_execution()
            .clear_held_back_reasons(pool)
            .await
    {
        warn!(tenant = %tenant, pool = %pool, error = %e, "fleet autoscale: held-back wait reasons not cleared");
    }
}

/// Writes the idle time of the pool, only when it changes. It does not write
/// it for a pool at its min with no idle time: that pool has nothing to do.
#[cfg(feature = "postgres")]
async fn write_idle(ctx: &StepContext<'_>, target: &PoolTarget<'_>, view: &PoolView, min: u32) {
    let stored_idle = view.idle_since.is_some();
    let idle = !target.now.busy;
    if idle != stored_idle
        && (target.desired > min || stored_idle)
        && let Err(e) = ctx
            .admin_dal
            .agent_pool_scale()
            .set_idle(target.tenant, target.pool, idle)
            .await
    {
        warn!(tenant = %target.tenant, pool = %target.pool, error = %e, "fleet autoscale: idle state not written");
    }
}

/// Writes a higher count of a pool: the desired count of `default`, or the
/// scale row of another pool.
#[cfg(feature = "postgres")]
async fn scale_up(ctx: &StepContext<'_>, target: &PoolTarget<'_>, to: u32) {
    let (tenant, pool) = (target.tenant, target.pool);
    let written = if pool == DEFAULT_AGENT_POOL {
        ctx.admin_dal
            .agent_desired()
            .set_desired_autoscaled(tenant, to)
            .await
    } else {
        ctx.admin_dal
            .agent_pool_scale()
            .set_desired(tenant, pool, to)
            .await
    };
    match written {
        Ok(()) => {
            metrics::counter!("cloacina_fleet_pool_scaled_total", "direction" => "up").increment(1);
            info!(
                tenant = %tenant,
                pool = %pool,
                from = target.desired,
                to,
                waiting = target.now.waiting,
                needed = target.now.needed,
                "fleet autoscale: pool scaled up for waiting work"
            );
        }
        Err(e) => {
            warn!(tenant = %tenant, pool = %pool, error = %e, "fleet autoscale: scale-up not written")
        }
    }
}

/// Lowers the count of a pool with work by one, when its first idle agent is
/// still spare.
#[cfg(feature = "postgres")]
async fn step_down(
    ctx: &StepContext<'_>,
    target: &PoolTarget<'_>,
    agents: &super::removal::PoolAgents,
    to: u32,
) {
    let (tenant, pool) = (target.tenant, target.pool);
    // Read the work again just before the write: the agent
    // that goes must still be idle, and nothing wait.
    let Some(chosen) = agents.first_idle().cloned() else {
        return;
    };
    let Some(fresh) = still_spare(
        &target.work.dal,
        pool,
        target.settings,
        &target.work.live,
        &chosen,
        target.max,
    )
    .await
    else {
        return;
    };
    super::removal::set_pool_agents(tenant, pool, fresh, target.ttl);
    if let Err(e) = write_scale_down(&ctx.admin_dal, tenant, pool, to).await {
        warn!(tenant = %tenant, pool = %pool, error = %e, "fleet autoscale: step-down not written");
        return;
    }
    metrics::counter!("cloacina_fleet_pool_scaled_total", "direction" => "down").increment(1);
    info!(
        tenant = %tenant,
        pool = %pool,
        from = target.desired,
        to,
        agent = %chosen.agent_id,
        spare_s = ctx.inputs.cfg.idle.as_secs(),
        "fleet autoscale: one idle agent of a pool with work goes"
    );
}

/// Lowers the count of an idle pool to its min, when it is still idle.
#[cfg(feature = "postgres")]
async fn scale_down(ctx: &StepContext<'_>, target: &PoolTarget<'_>, to: u32) {
    let (tenant, pool) = (target.tenant, target.pool);
    // Read the work again just before the write: a task placed
    // since the first read keeps the pool.
    if still_busy(&target.work.dal, pool, &target.work.live).await {
        return;
    }
    match write_scale_down(&ctx.admin_dal, tenant, pool, to).await {
        Ok(()) => {
            metrics::counter!("cloacina_fleet_pool_scaled_total", "direction" => "down")
                .increment(1);
            info!(
                tenant = %tenant,
                pool = %pool,
                from = target.desired,
                to,
                idle_s = ctx.inputs.cfg.idle.as_secs(),
                "fleet autoscale: idle pool scaled down to its min"
            );
        }
        Err(e) => {
            warn!(tenant = %tenant, pool = %pool, error = %e, "fleet autoscale: scale-down not written")
        }
    }
}

/// Writes a lower count of a pool, and the time of the scale-down. The count
/// of `default` is its desired count. The count of another pool is in its
/// scale row.
#[cfg(feature = "postgres")]
async fn write_scale_down(
    admin_dal: &DAL,
    tenant: &str,
    pool: &str,
    to: u32,
) -> Result<(), cloacina::error::ValidationError> {
    if pool == DEFAULT_AGENT_POOL {
        admin_dal
            .agent_desired()
            .set_desired_autoscaled(tenant, to)
            .await?;
        admin_dal
            .agent_pool_scale()
            .record_scale_down(tenant, pool, None)
            .await
    } else {
        admin_dal
            .agent_pool_scale()
            .record_scale_down(tenant, pool, Some(to))
            .await
    }
}

/// Is the pool still spare (CLOACINA-T-1145)? The step reads this again just
/// before a step-down: `chosen` is still idle, and nothing waiting needs an
/// agent. Gives the agents of the pool as read now. A read that fails counts
/// as not spare.
#[cfg(feature = "postgres")]
async fn still_spare(
    tenant_dal: &DAL,
    pool: &str,
    settings: &AgentPoolSettings,
    tenant_live: &[FleetAgent],
    chosen: &super::removal::AgentRef,
    max: u32,
) -> Option<super::removal::PoolAgents> {
    let placements = tenant_dal.task_execution().fleet_placements().await.ok()?;
    let demand = tenant_dal
        .task_execution()
        .waiting_demand_by_pool()
        .await
        .ok()?;
    let live = tenant_live
        .iter()
        .filter(|a| agent_pool_of(&a.capabilities) == pool)
        .count() as u32;
    let now = pool_now(
        pool,
        settings,
        tenant_live,
        &placements,
        &demand,
        max.saturating_sub(live),
    );
    let agents = super::removal::PoolAgents::of(pool, tenant_live, &placements);
    (now.spare() && agents.idle.first() == Some(chosen)).then_some(agents)
}

/// Is there work on the pool now: a task placed on one of its agents, or a
/// waiting task of the pool? A read that fails counts as busy.
#[cfg(feature = "postgres")]
async fn still_busy(tenant_dal: &DAL, pool: &str, tenant_live: &[FleetAgent]) -> bool {
    let placements = match tenant_dal.task_execution().fleet_placements().await {
        Ok(p) => p,
        Err(_) => return true,
    };
    let pool_agents: HashSet<&str> = tenant_live
        .iter()
        .filter(|a| agent_pool_of(&a.capabilities) == pool)
        .map(|a| a.agent_id.as_str())
        .collect();
    if placements
        .iter()
        .any(|p| pool_agents.contains(p.agent_id.as_str()))
    {
        return true;
    }
    match tenant_dal.task_execution().waiting_demand_by_pool().await {
        Ok(d) => d.iter().any(|d| d.pool == pool && d.count > 0),
        Err(_) => true,
    }
}

fn set_gauges(tenant: &str, pool: &str, now: &PoolNow, view: &PoolView, decision: PoolDecision) {
    let desired = match decision {
        PoolDecision::Up(n) | PoolDecision::Down(n) | PoolDecision::StepDown(n) => n,
        PoolDecision::Hold => view.desired,
    };
    let labels = [("tenant", tenant.to_string()), ("pool", pool.to_string())];
    metrics::gauge!("cloacina_fleet_pool_agents_desired", &labels).set(desired as f64);
    metrics::gauge!("cloacina_fleet_pool_agents_ready", &labels).set(now.live as f64);
    metrics::gauge!("cloacina_fleet_pool_cpu_requested_millis", &labels)
        .set(now.cpu_requested_millis as f64);
    metrics::gauge!("cloacina_fleet_pool_cpu_offered_millis", &labels)
        .set(now.cpu_offered_millis as f64);
    metrics::gauge!("cloacina_fleet_pool_memory_requested_bytes", &labels)
        .set(now.memory_requested_bytes as f64);
    metrics::gauge!("cloacina_fleet_pool_memory_offered_bytes", &labels)
        .set(now.memory_offered_bytes as f64);
    metrics::gauge!("cloacina_fleet_pool_waiting_tasks", &labels).set(now.waiting as f64);
    metrics::gauge!("cloacina_fleet_pool_waiting_unplaceable_tasks", &labels)
        .set(now.unplaceable as f64);
}

/// Describes the pool metrics. The server calls it once at start.
pub fn describe_metrics() {
    metrics::describe_gauge!(
        "cloacina_fleet_pool_agents_desired",
        "Agents the autoscaler wants for a tenant's pool (CLOACINA-T-1029)."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_pool_agents_ready",
        "Live agents of a tenant's pool."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_pool_cpu_requested_millis",
        "CPU in flight and waiting on a tenant's pool, in millicores."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_pool_cpu_offered_millis",
        "CPU the live agents of a tenant's pool offer, in millicores."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_pool_memory_requested_bytes",
        "Memory in flight and waiting on a tenant's pool, in bytes."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_pool_memory_offered_bytes",
        "Memory the live agents of a tenant's pool offer to tasks, in bytes."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_pool_waiting_tasks",
        "Tasks of a tenant's pool that wait for an agent."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_pool_waiting_unplaceable_tasks",
        "Waiting tasks larger than one agent of their pool: more agents cannot place them."
    );
    metrics::describe_counter!(
        "cloacina_fleet_pool_scaled_total",
        "Changes of a pool's agent count by the autoscaler, by direction (up, down)."
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const GI: u64 = 1 << 30;

    fn agent(id: &str, pool: &str, slots: u32, memory: Option<u64>) -> FleetAgent {
        let mut a = crate::agent_registry::test_fleet_agent(id, slots, Some("acme"));
        if pool != DEFAULT_AGENT_POOL {
            a.capabilities = vec![format!("pool:{pool}")];
        }
        a.memory_bytes = memory;
        a
    }

    fn demand(pool: &str, memory: Option<u64>, count: u64) -> WaitingDemand {
        WaitingDemand {
            pool: pool.to_string(),
            cpu_request_millis: None,
            memory_request_bytes: memory,
            count,
        }
    }

    fn sized(memory: &str, slots: u32) -> AgentPoolSettings {
        AgentPoolSettings {
            memory_limit: Some(memory.to_string()),
            max_concurrency: Some(slots),
            min_agents: Some(0),
            max_agents: Some(3),
            ..Default::default()
        }
    }

    /// With no live agent, the size comes from the settings, less the own memory
    /// share of the agent.
    #[test]
    fn the_size_of_a_new_agent_comes_from_the_settings() {
        let size = pool_agent_size(&sized("8Gi", 8), &[]);
        assert_eq!(size.slots, 8);
        assert_eq!(
            size.memory_bytes,
            Some(8 * GI - cloacina_api_types::DEFAULT_AGENT_RESERVED_MEMORY_BYTES)
        );
        let slots_only = pool_agent_size(&AgentPoolSettings::default(), &[]);
        assert_eq!((slots_only.slots, slots_only.memory_bytes), (4, None));
        let live = agent("a1", "big", 2, Some(30 * GI));
        let from_live = pool_agent_size(&sized("8Gi", 8), &[&live]);
        assert_eq!(
            (from_live.slots, from_live.memory_bytes),
            (2, Some(30 * GI))
        );
    }

    /// The acceptance case: ten 2 Gi tasks on 8 Gi agents with max 3, at zero
    /// agents. The agents give 8 Gi less their share, so three tasks fit on each.
    /// Three agents hold nine tasks, and the max holds the tenth back.
    #[test]
    fn ten_2gi_tasks_at_zero_ask_for_the_max() {
        let now = pool_now(
            "big",
            &sized("8Gi", 8),
            &[],
            &[],
            &[demand("big", Some(2 * GI), 10)],
            3,
        );
        assert_eq!(now.needed, 3);
        assert!(now.busy);
        assert_eq!(now.waiting, 10);
        assert_eq!(now.memory_requested_bytes, 20 * GI);
        assert_eq!(now.over_max, 1, "the max holds the tenth back");
    }

    /// CLOACINA-T-1167: a pool whose max holds back a scale-up gets `pool_at_max`
    /// with the pool and the max. The pool `default` gets `tenant_agent_limit`
    /// with the limit. When the autoscaler holds nothing back, there is no reason.
    #[test]
    fn a_held_back_scale_up_names_the_max() {
        use cloacina_api_types::TaskWaitReason as W;
        let at_max = pool_now(
            "big",
            &sized("8Gi", 8),
            &[
                agent("b1", "big", 8, Some(8 * GI)),
                agent("b2", "big", 8, Some(8 * GI)),
                agent("b3", "big", 8, Some(8 * GI)),
            ],
            &[],
            &[demand("big", Some(4 * GI), 7)],
            0,
        );
        // Two fit on each live agent; the seventh fits nowhere.
        assert_eq!(at_max.over_max, 1);
        let why = held_back_reason("acme", "big", 3, at_max.over_max).expect("held back");
        assert_eq!(why.code, W::POOL_AT_MAX);
        assert!(
            why.message
                .contains("pool big of tenant acme is at its max of 3"),
            "{}",
            why.message
        );

        let why = held_back_reason("acme", DEFAULT_AGENT_POOL, 2, 5).expect("held back");
        assert_eq!(why.code, W::TENANT_AGENT_LIMIT);
        assert!(
            why.message
                .contains("tenant acme is at its agent limit of 2"),
            "{}",
            why.message
        );

        // Room for more agents: nothing is held back.
        let room = pool_now(
            "big",
            &sized("8Gi", 8),
            &[],
            &[],
            &[demand("big", Some(2 * GI), 3)],
            3,
        );
        assert_eq!(room.over_max, 0);
        assert!(held_back_reason("acme", "big", 3, room.over_max).is_none());
    }

    /// Work of another pool, or the agents of another tenant, does not count.
    #[test]
    fn only_the_pools_own_agents_and_work_count() {
        let mut other_tenant = agent("x1", "big", 8, Some(8 * GI));
        other_tenant.tenant_id = Some("beta".to_string());
        let default_agent = agent("d1", DEFAULT_AGENT_POOL, 4, None);
        let tenant_live = vec![default_agent];
        let now = pool_now(
            "big",
            &sized("8Gi", 8),
            &tenant_live,
            &[],
            &[demand(DEFAULT_AGENT_POOL, None, 5)],
            3,
        );
        assert_eq!((now.live, now.needed, now.busy), (0, 0, false));
    }

    /// An agent with work in flight keeps the pool busy.
    #[test]
    fn an_agent_with_work_in_flight_keeps_the_pool_busy() {
        let mut a = agent("a1", "big", 8, Some(8 * GI));
        a.in_flight = 1;
        a.available_capacity = 7;
        let now = pool_now("big", &sized("8Gi", 8), &[a], &[], &[], 2);
        assert!(now.busy);
        assert_eq!(now.needed, 0);
        // A placement the server holds counts too.
        let idle = agent("a1", "big", 8, Some(8 * GI));
        let placed = FleetPlacement {
            task_id: cloacina::database::universal_types::UniversalUuid::new_v4(),
            agent_id: "a1".to_string(),
            cpu_request_millis: None,
            memory_request_bytes: Some(GI),
        };
        let now = pool_now("big", &sized("8Gi", 8), &[idle], &[placed], &[], 2);
        assert!(now.busy);
    }

    /// A task larger than one agent does not keep the pool busy and does not scale
    /// it.
    #[test]
    fn an_unplaceable_task_neither_scales_nor_holds_the_pool() {
        let now = pool_now(
            "big",
            &sized("8Gi", 8),
            &[],
            &[],
            &[demand("big", Some(16 * GI), 1)],
            3,
        );
        assert_eq!((now.needed, now.unplaceable, now.busy), (0, 1, false));
    }

    /// CLOACINA-T-1145: a pool with a busy agent, an idle agent and nothing
    /// waiting has a spare agent. Waiting work that fits, or no idle agent, is not
    /// spare. An unplaceable task does not count.
    #[test]
    fn a_busy_pool_with_an_idle_agent_and_nothing_waiting_is_spare() {
        let mut busy = agent("a1", "big", 8, Some(8 * GI));
        busy.in_flight = 1;
        let idle = agent("a2", "big", 8, Some(8 * GI));
        let pool = vec![busy.clone(), idle];
        let now = pool_now("big", &sized("8Gi", 8), &pool, &[], &[], 1);
        assert_eq!((now.busy, now.idle), (true, 1));
        assert!(now.spare());
        let waiting = pool_now(
            "big",
            &sized("8Gi", 8),
            &pool,
            &[],
            &[demand("big", Some(GI), 1)],
            1,
        );
        assert!(!waiting.spare(), "a waiting task needs the idle agent");
        let unplaceable = pool_now(
            "big",
            &sized("8Gi", 8),
            &pool,
            &[],
            &[demand("big", Some(16 * GI), 1)],
            1,
        );
        assert!(unplaceable.spare(), "no agent of the pool can hold it");
        let all_busy = pool_now("big", &sized("8Gi", 8), &[busy], &[], &[], 1);
        assert!(!all_busy.spare());
        // A whole idle pool is idle, not spare.
        let none_busy = pool_now(
            "big",
            &sized("8Gi", 8),
            &[agent("a3", "big", 8, Some(8 * GI))],
            &[],
            &[],
            1,
        );
        assert!(!none_busy.busy && !none_busy.spare());
    }

    #[test]
    fn a_pool_with_no_min_keeps_its_count_at_its_max() {
        let fixed = AgentPoolSettings {
            max_agents: Some(2),
            ..Default::default()
        };
        assert_eq!(other_pool_bounds(&fixed, None), (2, 2, 2));
        assert_eq!(other_pool_bounds(&fixed, Some(0)), (2, 2, 2));
        let scaled = sized("8Gi", 8);
        assert_eq!(other_pool_bounds(&scaled, None), (0, 3, 0));
        assert_eq!(other_pool_bounds(&scaled, Some(2)), (0, 3, 2));
        assert_eq!(other_pool_bounds(&scaled, Some(9)), (0, 3, 3));
    }
}
