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

//! The roster of the agent fleet (CLOACINA-T-0631, in the database since
//! CLOACINA-T-0916).
//!
//! The roster is in the `fleet_agents` table of the admin schema. Thus the
//! roster is correct across server replicas behind a load balancer without
//! affinity. This applies to register and heartbeat state, selection in the
//! same tenant, capacity views, and the reclaim of dead agents. The in-memory
//! map per
//! replica that the table replaces made heartbeats flap. It also made the
//! reclaim fire on agents that were alive on another replica. Reads keep only
//! agents with a recent heartbeat ([`AgentRegistry::live_agents`]).
//!
//! The one-time secret keys of each agent (CLOACINA-T-0861 / D-5) are in the
//! shared `fleet_agent_keys` table too (CLOACINA-T-1172). Thus:
//! - a key posted through a replica serves a dispatch from each replica;
//! - the heartbeat replenish signal is the same on each replica;
//! - a dispatch takes a key with one delete of its row, so it uses each key
//!   once.
//!
//! One thing stays local to the replica on purpose: **a cached roster
//! snapshot** (`AgentRegistry::cached_agents`). The sync
//! `TaskExecutor::has_capacity()` and `metrics()` calls use it. Each async
//! roster access and each tick of the fleet sweeper refresh it. Selection and
//! reclaim never use it.

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use cloacina::error::ValidationError;
use cloacina::security::ownership::{AgentOwner, Principal, Refusal};
use cloacina_fleet_protocol::EphemeralKeyEntry;
use cloacina_service_dal::ServiceDal;
use cloacina_service_dal::{FleetAgent, FleetAgentRegistration};

use crate::package_needs::PackageNeeds;

/// The roster of the agents, for each replica of the server. See the module
/// documentation.
pub struct AgentRegistry {
    /// The admin (public-schema) database. The roster is global to the server,
    /// as the delivery outbox is.
    dal: cloacina::dal::DAL,
    /// The heartbeat window for "live": the heartbeat interval × the allowed
    /// misses (CLOACINA-T-0639).
    liveness_timeout: Duration,
    /// The last known live roster, for the sync `has_capacity()`/`metrics()` path.
    cache: RwLock<Vec<FleetAgent>>,
    /// CLOACINA-T-1027: one placement at a time in this process. See
    /// [`AgentRegistry::placement_guard`].
    placement_lock: tokio::sync::Mutex<()>,
    /// CLOACINA-T-1191: whether the sweep holds its evictions after a
    /// database outage. See [`AgentRegistry::sweep_dead`].
    sweep_hold: std::sync::Mutex<SweepHold>,
}

/// The sweep's view of the database (CLOACINA-T-1191).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SweepHold {
    /// The last sweep read the database: evictions go on as usual.
    Off,
    /// A sweep failed: the database is away. No eviction occurs.
    Outage,
    /// The database came back: no eviction occurs before this instant.
    Until(Instant),
}

impl AgentRegistry {
    /// Makes the registry on the admin database. An agent is live while its last
    /// heartbeat is not older than `liveness_timeout` (one second or more).
    pub fn new(database: cloacina::database::Database, liveness_timeout: Duration) -> Self {
        Self {
            dal: cloacina::dal::DAL::new(database),
            liveness_timeout: liveness_timeout.max(Duration::from_secs(1)),
            cache: RwLock::new(Vec::new()),
            placement_lock: tokio::sync::Mutex::new(()),
            sweep_hold: std::sync::Mutex::new(SweepHold::Off),
        }
    }

    fn set_sweep_hold(&self, hold: SweepHold) {
        *self.sweep_hold.lock().unwrap_or_else(|e| e.into_inner()) = hold;
    }

    /// Hold this guard while you place a task on an agent (CLOACINA-T-1027). Hold
    /// it from the read of the tasks in flight, through the selection, to the
    /// check after the write of the placement.
    ///
    /// The scheduler dispatches many tasks at once. Without the guard, they all
    /// read the same load and select the same agent. Then each sees the others'
    /// placements in the check, and all withdraw. With the guard, the placements
    /// of one server process go one after another, and each sees the ones before
    /// it. The check after the write is then only for another server replica,
    /// which this lock does not reach.
    pub(crate) async fn placement_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.placement_lock.lock().await
    }

    // ── roster (DB-backed, multi-replica) ──────────────────────────────────

    /// Registers an agent for the key `by`, and sets its one-time key pool to
    /// `keys` in the shared table (CLOACINA-T-1172). This drops the keys of an
    /// earlier process with the same id. The key becomes the owner of the row
    /// (CLOACINA-T-1051). `Ok(Err(_))`: another tenant or another key holds the
    /// id. Then the function writes nothing, and the holder keeps its key pool.
    ///
    /// # Errors
    ///
    /// Returns the error of the database when it cannot write the row or the keys.
    pub async fn register(
        &self,
        reg: FleetAgentRegistration,
        keys: Vec<EphemeralKeyEntry>,
        by: &Principal,
    ) -> Result<Result<(), Refusal>, ValidationError> {
        let agent_id = reg.agent_id.clone();
        if let Err(refusal) = self.dal.fleet_agents().register(reg, by).await? {
            return Ok(Err(refusal));
        }
        self.dal.fleet_agent_keys().replace(&agent_id, keys).await?;
        self.refresh_cache().await;
        Ok(Ok(()))
    }

    /// Records a heartbeat (capacity and recency). Returns `true` if and only if
    /// the agent is in the roster, on ANY replica. `false` means that the agent
    /// must register again.
    ///
    /// # Errors
    ///
    /// Returns the error of the database when it cannot write the heartbeat.
    pub async fn record_heartbeat(
        &self,
        agent_id: &str,
        in_flight: u32,
        available_capacity: u32,
    ) -> Result<bool, ValidationError> {
        let known = self
            .dal
            .fleet_agents()
            .record_heartbeat(agent_id, in_flight, available_capacity)
            .await?;
        if known {
            self.refresh_cache().await;
        }
        Ok(known)
    }

    /// Who holds an agent id: the tenant and the owner key of its roster row. The
    /// function reads them from the shared table, so each replica gives the same
    /// answer. `None` when the agent is unknown. The ownership checks of the agent
    /// routes and of the delivery socket use it.
    ///
    /// # Errors
    ///
    /// Returns the error of the database when it cannot read the roster.
    pub async fn agent_owner(&self, agent_id: &str) -> Result<Option<AgentOwner>, ValidationError> {
        self.dal.fleet_agents().agent_owner(agent_id).await
    }

    /// The live fleet (heartbeat within `liveness_timeout`), from the shared
    /// table. It is the source of truth for selection, capacity views, operator
    /// lists and the use figure of the autoscaler. It also refreshes the local
    /// cache of the replica.
    ///
    /// # Errors
    ///
    /// Returns the error of the database when it cannot read the roster.
    pub async fn live_agents(&self) -> Result<Vec<FleetAgent>, ValidationError> {
        let live = self
            .dal
            .fleet_agents()
            .list_live(self.liveness_timeout)
            .await?;
        if let Ok(mut c) = self.cache.write() {
            *c = live.clone();
        }
        Ok(live)
    }

    /// The local snapshot of the replica from the last roster read. Only the sync
    /// `TaskExecutor::has_capacity()` and `metrics()` calls use it. Each async
    /// roster access and each tick of the fleet sweeper refresh it. It can be up
    /// to one heartbeat interval behind the database. Selection and reclaim never
    /// use it.
    pub(crate) fn cached_agents(&self) -> Vec<FleetAgent> {
        self.cache
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Reads the live roster again into the local cache (best effort).
    pub(crate) async fn refresh_cache(&self) {
        if let Ok(live) = self
            .dal
            .fleet_agents()
            .list_live(self.liveness_timeout)
            .await
            && let Ok(mut c) = self.cache.write()
        {
            *c = live;
        }
    }

    /// Evicts the agents whose heartbeat is older than `liveness_timeout`.
    /// Returns the records that THIS replica evicted. The DAL deletes each row
    /// with a compare and set. Thus sweepers on other replicas never own the same
    /// reclaim. The DAL deletes the one-time keys of the evicted agents with their
    /// rows. Refreshes the cache.
    ///
    /// After a database outage (CLOACINA-T-1191): while the database is away, no
    /// agent can write a heartbeat. Thus, when the database comes back, the
    /// heartbeat of each agent is old. A failed sweep starts an outage. The first
    /// sweep that reads the database again starts a hold of one liveness window.
    ///
    /// No eviction occurs until the hold ends. Thus each live agent has a full
    /// window to send a heartbeat. A read error during the hold starts the outage
    /// again. An agent that died during the outage stays in the roster one window
    /// longer.
    ///
    /// # Errors
    ///
    /// Returns the error of the database when it cannot read the roster or evict an
    /// agent.
    pub async fn sweep_dead(&self) -> Result<Vec<FleetAgent>, ValidationError> {
        let hold = *self.sweep_hold.lock().unwrap_or_else(|e| e.into_inner());
        if hold != SweepHold::Off {
            let live = match self
                .dal
                .fleet_agents()
                .list_live(self.liveness_timeout)
                .await
            {
                Ok(live) => live,
                Err(e) => {
                    self.set_sweep_hold(SweepHold::Outage);
                    return Err(e);
                }
            };
            if let Ok(mut c) = self.cache.write() {
                *c = live;
            }
            let until = match hold {
                SweepHold::Until(until) => until,
                _ => {
                    tracing::info!(
                        hold_s = self.liveness_timeout.as_secs(),
                        "fleet: the database is back; no agent is evicted for one liveness window"
                    );
                    Instant::now() + self.liveness_timeout
                }
            };
            if Instant::now() < until {
                self.set_sweep_hold(SweepHold::Until(until));
                return Ok(Vec::new());
            }
            self.set_sweep_hold(SweepHold::Off);
        }
        let dead = match self
            .dal
            .fleet_agents()
            .sweep_dead(self.liveness_timeout)
            .await
        {
            Ok(dead) => dead,
            Err(e) => {
                self.set_sweep_hold(SweepHold::Outage);
                return Err(e);
            }
        };
        self.refresh_cache().await;
        Ok(dead)
    }

    /// Removes an agent and its one-time keys from the roster. Idempotent.
    ///
    /// # Errors
    ///
    /// Returns the error of the database when it cannot remove the row.
    pub async fn deregister(&self, agent_id: &str) -> Result<(), ValidationError> {
        self.dal.fleet_agents().delete(agent_id).await
    }

    // ── one-time key pools (shared table, CLOACINA-T-1172) ─────────────────

    /// CLOACINA-T-0861 / D-5: takes exactly ONE unused one-time key of the agent,
    /// the oldest first. It removes the key from the shared pool, so no replica
    /// can give it out again. `Ok(None)`: the pool is empty. The caller then sends
    /// no secrets (never plaintext, never a key again), and the task waits.
    ///
    /// # Errors
    ///
    /// Returns the error of the database when it cannot take the key.
    pub async fn consume_secret_key(
        &self,
        agent_id: &str,
    ) -> Result<Option<EphemeralKeyEntry>, ValidationError> {
        self.dal.fleet_agent_keys().take(agent_id).await
    }

    /// CLOACINA-T-0861 / D-5: adds new one-time keys to the shared pool of the
    /// agent. Returns the number of keys that the pool took. The pool skips a key
    /// id that it has already. The caller first checks that the key holds the
    /// agent.
    ///
    /// # Errors
    ///
    /// Returns the error of the database when it cannot write the keys.
    pub async fn replenish_secret_keys(
        &self,
        agent_id: &str,
        entries: Vec<EphemeralKeyEntry>,
    ) -> Result<usize, ValidationError> {
        self.dal.fleet_agent_keys().add(agent_id, entries).await
    }

    /// CLOACINA-T-0861 / D-5: the number of keys that the agent must add to get
    /// to `target` in its shared pool. The heartbeat replenish signal uses it.
    /// Each replica gives the same answer.
    ///
    /// # Errors
    ///
    /// Returns the error of the database when it cannot count the keys.
    pub async fn key_pool_deficit(
        &self,
        agent_id: &str,
        target: usize,
    ) -> Result<usize, ValidationError> {
        let held = self.dal.fleet_agent_keys().count(agent_id).await?;
        Ok(target.saturating_sub(held))
    }
}

/// What a task asks of an agent (CLOACINA-T-1027): its pool, and its CPU and
/// memory requests. It comes from the task's
/// [`TaskPlacement`](cloacina_api_types::TaskPlacement).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskDemand<'a> {
    /// The pool the task runs in.
    pub pool: &'a str,
    /// The CPU request in millicores. `None` = the task declares none.
    pub cpu_millis: Option<u64>,
    /// The memory request in bytes. `None` = the task declares none.
    pub memory_bytes: Option<u64>,
}

impl<'a> TaskDemand<'a> {
    /// Work for `pool` with no request.
    pub fn pool(pool: &'a str) -> Self {
        Self {
            pool,
            cpu_millis: None,
            memory_bytes: None,
        }
    }

    /// The demand of a task with this placement.
    pub fn of(placement: &'a cloacina_api_types::TaskPlacement) -> Self {
        Self {
            pool: placement.pool_name(),
            cpu_millis: placement.cpu_millis(),
            memory_bytes: placement.memory_bytes(),
        }
    }
}

/// What the server's own placements have in flight on one agent
/// (CLOACINA-T-1027): the number of tasks, and the sum of what they count for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentLoad {
    /// The number of tasks.
    pub tasks: u32,
    /// The CPU that the tasks count for, in millicores.
    pub cpu_millis: u64,
    /// The memory that the tasks count for, in bytes.
    pub memory_bytes: u64,
}

/// The load of each agent that has any, by agent id.
pub type FleetLoad = HashMap<String, AgentLoad>;

/// What a task counts for on an agent, in one resource (CLOACINA-T-1027).
///
/// - The agent reports no total for the resource: nothing. Only its slot
///   count limits the agent.
/// - The task has a request: the request.
/// - The task has no request: the share of one slot, which is the agent's
///   total divided by its max concurrency. Thus an agent full of tasks with
///   no request is full at exactly its slot count, as before requests.
pub(crate) fn charge(request: Option<u64>, total: Option<u64>, max_concurrency: u32) -> u64 {
    match (total, request) {
        (None, _) => 0,
        (Some(_), Some(request)) => request,
        (Some(total), None) => total / u64::from(max_concurrency.max(1)),
    }
}

/// Adds up the tasks in flight (the placed task rows of
/// [`fleet_placements`](cloacina::dal::unified::task_execution::TaskExecutionDAL::fleet_placements))
/// into a load per agent. The function ignores a placement on an agent that
/// is not in `live`: that agent does not exist now.
pub(crate) fn fleet_load(
    live: &[FleetAgent],
    placements: &[cloacina::dal::unified::task_execution::FleetPlacement],
) -> FleetLoad {
    let mut load = FleetLoad::new();
    for placement in placements {
        let Some(agent) = live.iter().find(|a| a.agent_id == placement.agent_id) else {
            continue;
        };
        let entry = load.entry(agent.agent_id.clone()).or_default();
        entry.tasks += 1;
        entry.cpu_millis = entry.cpu_millis.saturating_add(charge(
            placement.cpu_request_millis,
            agent.cpu_millis,
            agent.max_concurrency,
        ));
        entry.memory_bytes = entry.memory_bytes.saturating_add(charge(
            placement.memory_request_bytes,
            agent.memory_bytes,
            agent.max_concurrency,
        ));
    }
    load
}

/// The free slots of an agent: the figure of its last heartbeat. It is never
/// more than its max concurrency less the tasks that the server placed on it.
/// The slot count is the upper limit, whatever the requests are.
pub(crate) fn free_slots(agent: &FleetAgent, load: &AgentLoad) -> u32 {
    agent
        .available_capacity
        .min(agent.max_concurrency.saturating_sub(load.tasks))
}

/// The free amount of one resource on an agent. `None` = the agent reports
/// no total for it.
fn free_of(total: Option<u64>, used: u64) -> Option<u64> {
    total.map(|total| total.saturating_sub(used))
}

/// Whether the task still fits on the agent: a free slot, and room for what
/// the task counts for in CPU and in memory.
pub fn fits(agent: &FleetAgent, load: &AgentLoad, demand: &TaskDemand<'_>) -> bool {
    if free_slots(agent, load) == 0 {
        return false;
    }
    let room = |request: Option<u64>, total: Option<u64>, used: u64| match free_of(total, used) {
        None => true,
        Some(free) => charge(request, total, agent.max_concurrency) <= free,
    };
    room(demand.cpu_millis, agent.cpu_millis, load.cpu_millis)
        && room(demand.memory_bytes, agent.memory_bytes, load.memory_bytes)
}

/// Whether the agent has more placed on it than it can hold. That is more
/// tasks than its max concurrency, or more CPU or memory than its total.
///
/// This is the check after the write of a placement (the race rule). A server
/// replica writes its placement, reads the load again, and takes the
/// placement back when this is true. Two replicas can select the last free
/// memory of one agent at the same moment. They cannot both pass this check.
pub(crate) fn over_committed(agent: &FleetAgent, load: &AgentLoad) -> bool {
    load.tasks > agent.max_concurrency
        || agent
            .cpu_millis
            .is_some_and(|total| load.cpu_millis > total)
        || agent
            .memory_bytes
            .is_some_and(|total| load.memory_bytes > total)
}

/// Whether the agent is in `pool` of `tenant`.
pub(crate) fn is_in(agent: &FleetAgent, tenant: &Option<String>, pool: &str) -> bool {
    &agent.tenant_id == tenant && cloacina_api_types::agent_pool_of(&agent.capabilities) == pool
}

/// The agents of a roster that registered `capability`.
pub(crate) fn capable_of(live: &[FleetAgent], capability: &str) -> Vec<FleetAgent> {
    live.iter()
        .filter(|a| a.capabilities.iter().any(|c| c == capability))
        .cloned()
        .collect()
}

/// Why a package waits when the agents of its tenant and pool cannot load its
/// plugin interface version (CLOACINA-T-1086). `None` when the version is not
/// the reason. The cases are: the package records no interface, the tenant and
/// pool have no agent, or one of their agents loads it.
pub(crate) fn plugin_interface_wait_reason(
    live: &[FleetAgent],
    task_tenant: &Option<String>,
    pool: &str,
    needs: &PackageNeeds,
) -> Option<String> {
    let here: Vec<&FleetAgent> = live
        .iter()
        .filter(|a| is_in(a, task_tenant, pool))
        .collect();
    if here.is_empty() || here.iter().any(|a| needs.interface_met_by(a)) {
        return None;
    }
    let mut wanted = needs.interfaces.clone();
    wanted.sort_unstable();
    let wanted: Vec<String> = wanted.iter().map(u32::to_string).collect();
    let mut seen: Vec<String> = here
        .iter()
        .map(|a| {
            a.plugin_interface_version
                .map(|v| v.to_string())
                .unwrap_or_else(|| "none".to_string())
        })
        .collect();
    seen.sort();
    seen.dedup();
    Some(format!(
        "no agent of tenant {}, pool {pool} loads plugin interface {} (agents here: {}); \
         upgrade the agents, or build the package again with a compiler of their release",
        task_tenant.as_deref().unwrap_or("public"),
        wanted.join(" and "),
        seen.join(", ")
    ))
}

/// What happens to a task whose package no agent of its tenant and pool loads
/// ([`plugin_interface_wait_reason`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InterfaceMiss {
    /// The task waits for an agent, as CLOACINA-T-1086 decided.
    WaitForAgent,
    /// The task waits for the new build of its package (CLOACINA-T-1774). The
    /// text is the reason that the task row records.
    WaitForBuild(String),
    /// No agent and no new build can run the task: it fails at once
    /// (CLOACINA-T-1085). The text names the versions and the step.
    Fail(String),
}

/// Decides between a wait and a failure for a task of `package`.
///
/// New agents are of the release of this server. A package of the interface of
/// this server, or of none, waits for one. A package of another interface
/// needs a new build. The compiler makes one build of each version in service,
/// and then records the interface that it checked. Until that record, the task
/// waits. After it, and for a superseded version, no build comes, and the task
/// fails.
pub(crate) fn interface_miss(
    wait_reason: &str,
    package: &cloacina::dal::unified::workflow_packages::DispatchPackage,
) -> InterfaceMiss {
    let server = cloacina::fleet::PLUGIN_INTERFACE_VERSION;
    let Some(built_for) = package
        .plugin_interface_version
        .filter(|built_for| *built_for != server)
    else {
        return InterfaceMiss::WaitForAgent;
    };
    let step = match &package.needs_new_build {
        Some(mark) => mark.clone(),
        None if package.superseded => format!(
            "version {} is built for plugin interface {built_for}; this release loads plugin \
             interface {server}. A newer version of the package is in service, and the compiler \
             builds only that version again. Start the workflow again to run it on the newer \
             version",
            package.version
        ),
        None if package.interface_checked_for != Some(server) => {
            return InterfaceMiss::WaitForBuild(format!(
                "the package is built for plugin interface {built_for}; the task waits until \
                 the compiler of this release builds the package again for plugin interface \
                 {server}"
            ));
        }
        None => cloacina::registry::plugin_interface::needs_new_build_reason(
            Some(built_for),
            "the stored library does not open here",
        ),
    };
    InterfaceMiss::Fail(format!(
        "no agent can run the package: {step} ({wait_reason})"
    ))
}

/// Why no agent can take a task (CLOACINA-T-1148): the reason that the task
/// row records while it waits. Call it when [`select_fleet_agent`] found no
/// agent, with the same inputs. The result is the first true item of:
///
/// 1. `plugin_interface`: the agents of the tenant and pool load another
///    plugin interface version (`plugin_interface_wait_reason`).
/// 2. `no_agent`: the tenant and pool have no live agent.
/// 3. `platform`: none of them runs on a platform that the package has a
///    build for.
/// 4. `too_large`: the task's requests are more than each of them holds when
///    empty.
/// 5. `no_capacity`: they are full now.
pub fn wait_reason(
    live: &[FleetAgent],
    task_tenant: &Option<String>,
    needs: &PackageNeeds,
    demand: &TaskDemand<'_>,
) -> cloacina_api_types::TaskWaitReason {
    wait_reason_of("task", live, task_tenant, needs, demand)
}

/// Why no agent can take a job that needs `capability`, as [`wait_reason`]
/// gives it for a task. `work` names the job in the text: `poll` or `reactor`.
/// `live` is the full roster. When the agents of the tenant and pool do not have
/// the capability, the code is `no_agent` and the text says so.
pub(crate) fn job_wait_reason(
    work: &str,
    capability: &str,
    live: &[FleetAgent],
    tenant: &Option<String>,
    needs: &PackageNeeds,
    demand: &TaskDemand<'_>,
) -> cloacina_api_types::TaskWaitReason {
    use cloacina_api_types::TaskWaitReason as Why;
    let here = |agents: &[FleetAgent]| {
        agents
            .iter()
            .filter(|a| is_in(a, tenant, demand.pool))
            .count()
    };
    let capable = capable_of(live, capability);
    let all = here(live);
    if all > 0 && here(&capable) == 0 {
        return Why::new(
            Why::NO_AGENT,
            format!(
                "none of the {all} live agent(s) of tenant {}, pool {} can run a {work}: they do \
                 not register the capability {capability}; upgrade them",
                tenant.as_deref().unwrap_or("public"),
                demand.pool
            ),
        );
    }
    wait_reason_of(work, &capable, tenant, needs, demand)
}

fn wait_reason_of(
    work: &str,
    live: &[FleetAgent],
    task_tenant: &Option<String>,
    needs: &PackageNeeds,
    demand: &TaskDemand<'_>,
) -> cloacina_api_types::TaskWaitReason {
    use cloacina_api_types::TaskWaitReason as Why;
    let tenant = task_tenant.as_deref().unwrap_or("public");
    let pool = demand.pool;
    if let Some(message) = plugin_interface_wait_reason(live, task_tenant, pool, needs) {
        return Why::new(Why::PLUGIN_INTERFACE, message);
    }
    let here: Vec<&FleetAgent> = live
        .iter()
        .filter(|a| is_in(a, task_tenant, pool))
        .collect();
    if here.is_empty() {
        return Why::new(
            Why::NO_AGENT,
            format!(
                "no live agent of tenant {tenant}, pool {pool}; the {work} runs when one registers"
            ),
        );
    }
    let runnable: Vec<&FleetAgent> = here.iter().copied().filter(|a| needs.met_by(a)).collect();
    if runnable.is_empty() {
        let mut agents: Vec<&str> = here.iter().map(|a| a.target_triple.as_str()).collect();
        agents.sort();
        agents.dedup();
        let built = needs
            .platforms
            .as_ref()
            .map(|ts| {
                let mut ts: Vec<&str> = ts.iter().map(String::as_str).collect();
                ts.sort();
                ts.dedup();
                ts.join(", ")
            })
            .filter(|ts| !ts.is_empty())
            .unwrap_or_else(|| "none".to_string());
        return Why::new(
            Why::PLATFORM,
            format!(
                "no agent of tenant {tenant}, pool {pool} runs on a platform the package is \
                 built for (package: {built}; agents: {})",
                agents.join(", ")
            ),
        );
    }
    let holds = |a: &FleetAgent| {
        let room = |request: Option<u64>, total: Option<u64>| {
            total.is_none_or(|total| charge(request, Some(total), a.max_concurrency) <= total)
        };
        a.max_concurrency > 0
            && room(demand.cpu_millis, a.cpu_millis)
            && room(demand.memory_bytes, a.memory_bytes)
    };
    let requests = demand.cpu_millis.is_some() || demand.memory_bytes.is_some();
    if requests && !runnable.iter().any(|a| holds(a)) {
        let asked = |what: &str, v: Option<u64>| v.map(|v| format!("{what} {v}"));
        let asks: Vec<String> = [
            asked("cpu_millis", demand.cpu_millis),
            asked("memory_bytes", demand.memory_bytes),
        ]
        .into_iter()
        .flatten()
        .collect();
        return Why::new(
            Why::TOO_LARGE,
            format!(
                "the {work} requests {}, more than any agent of tenant {tenant}, pool {pool} \
                 holds; lower the request or use larger agents",
                asks.join(" and ")
            ),
        );
    }
    Why::new(
        Why::NO_CAPACITY,
        format!(
            "the {} agent(s) of tenant {tenant}, pool {pool} that can run the {work} have no \
             free slot or no room for its requests now",
            runnable.len()
        ),
    )
}

/// Selects a live fleet agent for a task. The agent is in the same tenant as
/// the work and in the pool that the task names. It can run the package
/// ([`PackageNeeds::met_by`]). It
/// has a free slot and room for the CPU and memory requests of the task.
///
/// Tenant isolation (REQ-008) is here. `a.tenant_id == *task_tenant` is the
/// only gate between tenants. Thus an agent only gets work of its own tenant.
/// CLOACINA-T-0817: "public" is a real tenant. Public work has
/// `Some("public")` and matches only `Some("public")` agents.
///
/// Pools (CLOACINA-T-1021): an agent is in the pool that its `pool:<name>`
/// capability names. Without such a capability, it is in `default`
/// ([`cloacina_api_types::agent_pool_of`]). Work for a pool goes only to an
/// agent of that pool. A task with no pool is work for
/// [`cloacina_api_types::DEFAULT_AGENT_POOL`].
///
/// Packing (CLOACINA-T-1027): `load` is what the server has in flight on each
/// agent. The task must fit ([`fits`]). Of the agents where it fits, the agent
/// with the least free memory wins. Thus the agents with the most room stay
/// free for large tasks. Then the agent with the most free slots wins, then
/// the lowest agent id.
///
/// An agent that reports no memory total comes after each agent that reports
/// one. With no totals, this is the rule from before requests: the most free
/// slots.
pub fn select_fleet_agent<'a>(
    live: &'a [FleetAgent],
    task_tenant: &Option<String>,
    needs: &PackageNeeds,
    demand: &TaskDemand<'_>,
    load: &FleetLoad,
) -> Option<&'a FleetAgent> {
    let no_load = AgentLoad::default();
    live.iter()
        .filter(|a| is_in(a, task_tenant, demand.pool) && needs.met_by(a))
        .filter_map(|a| {
            let agent_load = load.get(&a.agent_id).unwrap_or(&no_load);
            fits(a, agent_load, demand).then(|| {
                let free_memory =
                    free_of(a.memory_bytes, agent_load.memory_bytes).unwrap_or(u64::MAX);
                let free = free_slots(a, agent_load);
                (
                    a,
                    (free_memory, std::cmp::Reverse(free), a.agent_id.as_str()),
                )
            })
        })
        .min_by(|(_, x), (_, y)| x.cmp(y))
        .map(|(a, _)| a)
}

#[cfg(test)]
pub(crate) fn test_fleet_agent(id: &str, cap: u32, tenant: Option<&str>) -> FleetAgent {
    FleetAgent {
        agent_id: id.to_string(),
        tenant_id: tenant.map(str::to_string),
        target_triple: "aarch64-apple-darwin".to_string(),
        capabilities: vec![],
        max_concurrency: cap,
        in_flight: 0,
        available_capacity: cap,
        registered_at: cloacina::database::universal_types::UniversalTimestamp::now(),
        last_heartbeat_at: cloacina::database::universal_types::UniversalTimestamp::now(),
        owner_key_id: None,
        cpu_millis: None,
        memory_bytes: None,
        agent_version: None,
        protocol_version: None,
        plugin_interface_version: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── wait reason (CLOACINA-T-1148) ────────────────────────────────────────

    fn why(
        live: &[FleetAgent],
        triples: Option<Vec<&str>>,
        demand: TaskDemand<'_>,
        interface: Option<u32>,
    ) -> cloacina_api_types::TaskWaitReason {
        let needs = PackageNeeds {
            interfaces: interface.into_iter().collect(),
            platforms: triples.map(|ts| ts.into_iter().map(str::to_string).collect()),
        };
        wait_reason(live, &Some("acme".to_string()), &needs, &demand)
    }

    #[test]
    fn the_wait_reason_names_each_case_with_its_code() {
        use cloacina_api_types::TaskWaitReason as W;
        let mac = || Some(vec!["aarch64-apple-darwin"]);

        // No agent of the tenant and pool: other tenants do not count.
        let other = vec![test_fleet_agent("x", 4, Some("other"))];
        let r = why(&other, mac(), TaskDemand::pool("default"), None);
        assert_eq!(r.code, W::NO_AGENT);
        assert!(
            r.message.contains("tenant acme, pool default"),
            "{}",
            r.message
        );

        // Agents of another plugin interface.
        let mut old = test_fleet_agent("old", 4, Some("acme"));
        old.plugin_interface_version = Some(7);
        let r = why(
            std::slice::from_ref(&old),
            mac(),
            TaskDemand::pool("default"),
            Some(8),
        );
        assert_eq!(r.code, W::PLUGIN_INTERFACE);
        assert!(r.message.contains("plugin interface 8"), "{}", r.message);

        // An agent of another platform.
        let mut linux = test_fleet_agent("linux", 4, Some("acme"));
        linux.target_triple = "x86_64-unknown-linux-gnu".to_string();
        let r = why(
            std::slice::from_ref(&linux),
            mac(),
            TaskDemand::pool("default"),
            None,
        );
        assert_eq!(r.code, W::PLATFORM);
        assert!(
            r.message.contains("x86_64-unknown-linux-gnu"),
            "{}",
            r.message
        );

        // A request no agent of the pool holds.
        let mut small = test_fleet_agent("small", 4, Some("acme"));
        small.memory_bytes = Some(1 << 30);
        let big = TaskDemand {
            pool: "default",
            cpu_millis: None,
            memory_bytes: Some(8 << 30),
        };
        let r = why(std::slice::from_ref(&small), mac(), big, None);
        assert_eq!(r.code, W::TOO_LARGE);

        // The same agent with no free slot: capacity. An interpreted package
        // (no triples) runs on any platform.
        let mut full = test_fleet_agent("full", 2, Some("acme"));
        full.available_capacity = 0;
        let r = why(
            std::slice::from_ref(&full),
            None,
            TaskDemand::pool("default"),
            None,
        );
        assert_eq!(r.code, W::NO_CAPACITY);
        assert!(r.message.contains("the 1 agent(s)"), "{}", r.message);
    }

    #[test]
    fn each_wait_reason_code_is_listed() {
        use cloacina_api_types::TaskWaitReason as W;
        for code in [
            W::PLUGIN_INTERFACE,
            W::NO_AGENT,
            W::PLATFORM,
            W::TOO_LARGE,
            W::NO_CAPACITY,
            W::AGENT_REFUSED,
            W::ARTIFACT_FETCH,
            W::DISPATCH_RETRY,
            W::SECRET_KEYS,
            W::POOL_AT_MAX,
            W::TENANT_AGENT_LIMIT,
            W::TASK_NOT_LOADED,
        ] {
            assert!(W::CODES.contains(&code), "{code}");
        }
        assert_eq!(W::CODES.len(), 12);
        for code in W::HELD_BACK.iter().chain(W::EXPLAINED_BY_A_MAX) {
            assert!(W::CODES.contains(code), "{code}");
        }
    }

    // ── plugin interface version (CLOACINA-T-1086) ───────────────────────────

    fn with_interface(id: &str, interface: Option<u32>) -> FleetAgent {
        let mut agent = test_fleet_agent(id, 4, Some("acme"));
        agent.plugin_interface_version = interface;
        agent
    }

    #[test]
    fn a_package_of_one_interface_goes_only_to_agents_of_that_interface() {
        let roster = [
            with_interface("old", Some(7)),
            with_interface("none", None),
            with_interface("new", Some(8)),
        ];
        let fitting = |needs: PackageNeeds| {
            let fitting = roster.iter().filter(|a| needs.met_by(a));
            fitting.map(|a| a.agent_id.as_str()).collect::<Vec<_>>()
        };
        assert_eq!(fitting(PackageNeeds::interface(8)), ["new"]);
        // No interface recorded: every agent, as before.
        assert_eq!(fitting(PackageNeeds::default()).len(), 3);
    }

    #[test]
    fn with_only_agents_of_another_interface_the_wait_reason_names_both() {
        let roster = vec![with_interface("old", Some(7)), with_interface("none", None)];
        let tenant = Some("acme".to_string());
        let reason =
            plugin_interface_wait_reason(&roster, &tenant, "default", &PackageNeeds::interface(8))
                .expect("reason");
        assert!(reason.contains("plugin interface 8"), "{reason}");
        assert!(reason.contains("7, none"), "{reason}");
        // An agent that fits: the interface is not the reason.
        let mut mixed = roster.clone();
        mixed.push(with_interface("new", Some(8)));
        assert_eq!(
            plugin_interface_wait_reason(&mixed, &tenant, "default", &PackageNeeds::interface(8)),
            None
        );
        // No agent of the tenant: not the interface either.
        assert_eq!(
            plugin_interface_wait_reason(
                &roster,
                &Some("other".into()),
                "default",
                &PackageNeeds::interface(8)
            ),
            None
        );
    }

    /// CLOACINA-T-1774: with only agents of another interface, a task waits
    /// while a new build of its package can come. CLOACINA-T-1085: it fails at
    /// once when none can come, and the error names the versions and the step.
    #[test]
    fn a_task_waits_for_the_new_build_and_fails_when_none_can_come() {
        use cloacina::dal::unified::workflow_packages::DispatchPackage;
        let server = cloacina::fleet::PLUGIN_INTERFACE_VERSION;
        let old = server - 1;
        let wait = plugin_interface_wait_reason(
            &[with_interface("new", Some(server))],
            &Some("acme".to_string()),
            "default",
            &PackageNeeds::interface(old),
        )
        .expect("the interface is the reason");
        let package = DispatchPackage {
            package_id: uuid::Uuid::nil(),
            version: "1.0.0".into(),
            content_hash: String::new(),
            language: "rust".into(),
            python_platforms: None,
            declared_secrets: None,
            plugin_interface_version: Some(old),
            needs_new_build: None,
            interface_checked_for: None,
            superseded: false,
            primary_target_triple: None,
        };
        let failure = |package: &DispatchPackage| match interface_miss(&wait, package) {
            InterfaceMiss::Fail(message) => message,
            other => panic!("the task fails: {other:?}"),
        };

        // No check yet, or the check of the release before: a build can come.
        for checked in [None, Some(old)] {
            let due = DispatchPackage {
                interface_checked_for: checked,
                ..package.clone()
            };
            let InterfaceMiss::WaitForBuild(reason) = interface_miss(&wait, &due) else {
                panic!("the task waits for the build");
            };
            assert!(reason.contains("the compiler of this release"), "{reason}");
        }

        // The compiler checked it, with a mark and with none.
        let checked = DispatchPackage {
            interface_checked_for: Some(server),
            ..package.clone()
        };
        let failed = failure(&checked);
        for part in [
            format!("built for plugin interface {old}"),
            format!("loads plugin interface {server}"),
            "publish the package again".to_string(),
        ] {
            assert!(failed.contains(&part), "{part}: {failed}");
        }
        let marked = failure(&DispatchPackage {
            needs_new_build: Some("the mark".into()),
            ..checked
        });
        assert!(marked.contains("the mark"), "{marked}");

        // The compiler builds no superseded version again.
        let gone = failure(&DispatchPackage {
            superseded: true,
            ..package.clone()
        });
        assert!(gone.contains("A newer version"), "{gone}");

        // The interface of the server, or none: an agent can come.
        for interface in [Some(server), None] {
            let fits = DispatchPackage {
                plugin_interface_version: interface,
                ..package.clone()
            };
            assert_eq!(interface_miss(&wait, &fits), InterfaceMiss::WaitForAgent);
        }
    }

    // The one-time key pools are in the database (CLOACINA-T-1172): their
    // tests are in `fleet_agent_keys` (SQLite), `tests::fleet_key_pool`
    // (Postgres, two replicas) and the executor's `refusals` tests.

    // ── selection over the live (DB-read) roster ─────────────────────────────

    use super::test_fleet_agent as agent;

    /// CLOACINA-T-0817: public work selects a `Some("public")` agent. It never
    /// selects the agent of a named tenant or the bootstrap/admin `None` agent.
    #[test]
    fn public_work_selects_a_public_agent_only() {
        let roster = vec![
            agent("acme-1", 16, Some("acme")),
            agent("public-1", 8, Some("public")),
            agent("admin-1", 32, None),
        ];
        let chosen = select_fleet_agent(
            &roster,
            &Some("public".to_string()),
            &PackageNeeds::default(),
            &TaskDemand::pool("default"),
            &FleetLoad::new(),
        )
        .expect("a public agent must be selectable for public work");
        assert_eq!(chosen.agent_id, "public-1");
    }

    /// The work of a named tenant matches only the agents of that tenant. The
    /// isolation holds in both directions.
    #[test]
    fn named_tenant_work_is_isolated_from_public_and_others() {
        let roster = vec![
            agent("public-1", 32, Some("public")),
            agent("acme-1", 4, Some("acme")),
            agent("beta-1", 64, Some("beta")),
        ];
        let chosen = select_fleet_agent(
            &roster,
            &Some("acme".to_string()),
            &PackageNeeds::default(),
            &TaskDemand::pool("default"),
            &FleetLoad::new(),
        )
        .expect("acme work must select the acme agent");
        assert_eq!(chosen.agent_id, "acme-1");

        assert!(
            select_fleet_agent(
                &roster,
                &Some("gamma".to_string()),
                &PackageNeeds::default(),
                &TaskDemand::pool("default"),
                &FleetLoad::new()
            )
            .is_none(),
            "work for a tenant with no agents must not leak onto another tenant"
        );
    }

    #[test]
    fn public_work_does_not_select_a_none_tenant_agent() {
        let roster = vec![agent("admin-1", 32, None)];
        assert!(
            select_fleet_agent(
                &roster,
                &Some("public".to_string()),
                &PackageNeeds::default(),
                &TaskDemand::pool("default"),
                &FleetLoad::new()
            )
            .is_none(),
            "a None-tenant (bootstrap/admin) agent must not serve public work"
        );
    }

    #[test]
    fn selection_skips_agents_without_capacity_or_runnable_arch() {
        let mut full = agent("full", 4, Some("t1"));
        full.available_capacity = 0;
        let mut wrong_arch = agent("wrong-arch", 4, Some("t1"));
        wrong_arch.target_triple = "x86_64-unknown-linux".to_string();
        let ok = agent("ok", 2, Some("t1"));
        let roster = vec![full, wrong_arch, ok];

        let needs = PackageNeeds::built_for(&["aarch64-apple-darwin"]);
        let chosen = select_fleet_agent(
            &roster,
            &Some("t1".to_string()),
            &needs,
            &TaskDemand::pool("default"),
            &FleetLoad::new(),
        )
        .unwrap();
        assert_eq!(chosen.agent_id, "ok");
    }

    // ── pools (CLOACINA-T-1021) ──────────────────────────────────────────────

    fn pool_agent(id: &str, cap: u32, pool: Option<&str>) -> FleetAgent {
        let mut a = agent(id, cap, Some("acme"));
        a.capabilities = vec!["python".to_string()];
        if let Some(pool) = pool {
            a.capabilities.push(format!("pool:{pool}"));
        }
        a
    }

    /// Default work never goes to an agent of another pool, also when that agent
    /// has the most free capacity or is the only live agent.
    #[test]
    fn default_work_never_selects_an_agent_of_another_pool() {
        let tenant = Some("acme".to_string());
        let roster = vec![
            pool_agent("big-1", 64, Some("big")),
            pool_agent("default-1", 2, Some("default")),
        ];
        let chosen = select_fleet_agent(
            &roster,
            &tenant,
            &PackageNeeds::default(),
            &TaskDemand::pool("default"),
            &FleetLoad::new(),
        )
        .unwrap();
        assert_eq!(chosen.agent_id, "default-1");

        let only_big = vec![pool_agent("big-1", 64, Some("big"))];
        assert!(
            select_fleet_agent(
                &only_big,
                &tenant,
                &PackageNeeds::default(),
                &TaskDemand::pool("default"),
                &FleetLoad::new()
            )
            .is_none()
        );
    }

    /// An agent that registered no pool capability (an agent started by hand, or
    /// from before pools) is in `default`.
    #[test]
    fn an_agent_with_no_pool_capability_counts_as_default() {
        let tenant = Some("acme".to_string());
        let roster = vec![
            pool_agent("big-1", 64, Some("big")),
            pool_agent("plain-1", 4, None),
        ];
        let chosen = select_fleet_agent(
            &roster,
            &tenant,
            &PackageNeeds::default(),
            &TaskDemand::pool("default"),
            &FleetLoad::new(),
        )
        .unwrap();
        assert_eq!(chosen.agent_id, "plain-1");
        // And it is not picked for another pool's work.
        let chosen = select_fleet_agent(
            &roster,
            &tenant,
            &PackageNeeds::default(),
            &TaskDemand::pool("big"),
            &FleetLoad::new(),
        )
        .unwrap();
        assert_eq!(chosen.agent_id, "big-1");
    }

    /// The pool rule does not weaken the tenant rule.
    #[test]
    fn pool_selection_stays_inside_the_tenant() {
        let mut other = pool_agent("other-big", 64, Some("big"));
        other.tenant_id = Some("globex".to_string());
        let roster = vec![other];
        assert!(
            select_fleet_agent(
                &roster,
                &Some("acme".to_string()),
                &PackageNeeds::default(),
                &TaskDemand::pool("big"),
                &FleetLoad::new()
            )
            .is_none()
        );
    }

    // ── requests and packing (CLOACINA-T-1027) ───────────────────────────────

    use cloacina::dal::unified::task_execution::FleetPlacement;
    use cloacina::database::universal_types::UniversalUuid;

    const GI: u64 = 1 << 30;

    /// An agent of `pool` with totals: `slots` slots, `cpus` CPUs, `gi` GiB.
    fn sized_agent(id: &str, pool: &str, slots: u32, cpus: u64, gi: u64) -> FleetAgent {
        let mut a = pool_agent(id, slots, Some(pool));
        a.cpu_millis = Some(cpus * 1000);
        a.memory_bytes = Some(gi * GI);
        a
    }

    fn demand(pool: &str, cpus: Option<u64>, gi: Option<u64>) -> TaskDemand<'_> {
        TaskDemand {
            pool,
            cpu_millis: cpus.map(|c| c * 1000),
            memory_bytes: gi.map(|g| g * GI),
        }
    }

    fn placed(agent: &str, cpus: Option<u64>, gi: Option<u64>) -> FleetPlacement {
        FleetPlacement {
            task_id: UniversalUuid::new_v4(),
            agent_id: agent.to_string(),
            cpu_request_millis: cpus.map(|c| c * 1000),
            memory_request_bytes: gi.map(|g| g * GI),
        }
    }

    fn acme() -> Option<String> {
        Some("acme".to_string())
    }

    /// Places tasks one after another, as the executor does: select, then add the
    /// placement, then select the next task against the new load.
    fn place_all(
        roster: &[FleetAgent],
        demands: &[TaskDemand<'_>],
    ) -> (Vec<Option<String>>, Vec<FleetPlacement>) {
        let mut placements = Vec::new();
        let mut chosen = Vec::new();
        for d in demands {
            let load = fleet_load(roster, &placements);
            let agent = select_fleet_agent(roster, &acme(), &PackageNeeds::default(), d, &load);
            if let Some(a) = agent {
                placements.push(FleetPlacement {
                    task_id: UniversalUuid::new_v4(),
                    agent_id: a.agent_id.clone(),
                    cpu_request_millis: d.cpu_millis,
                    memory_request_bytes: d.memory_bytes,
                });
            }
            chosen.push(agent.map(|a| a.agent_id.clone()));
        }
        (chosen, placements)
    }

    /// The acceptance case: an agent with 32 Gi holds one 24 Gi task and four
    /// 2 Gi tasks together. A second 24 Gi task finds no agent, and waits.
    #[test]
    fn a_32gi_agent_holds_one_24gi_and_four_2gi_tasks_and_a_second_24gi_waits() {
        let roster = vec![sized_agent("big-1", "large", 8, 16, 32)];
        let large = demand("large", Some(1), Some(24));
        let small = demand("large", Some(1), Some(2));
        let (chosen, placements) = place_all(&roster, &[large, small, small, small, small, large]);
        let on_big = Some("big-1".to_string());
        assert_eq!(
            chosen,
            vec![
                on_big.clone(),
                on_big.clone(),
                on_big.clone(),
                on_big.clone(),
                on_big,
                None
            ]
        );
        let load = fleet_load(&roster, &placements);
        assert_eq!(
            load["big-1"],
            AgentLoad {
                tasks: 5,
                cpu_millis: 5000,
                memory_bytes: 32 * GI
            }
        );
        // Full to the byte: not even a 1 Gi task fits, though three slots are free.
        assert!(
            select_fleet_agent(
                &roster,
                &acme(),
                &PackageNeeds::default(),
                &demand("large", None, Some(1)),
                &load
            )
            .is_none()
        );
        // When a 2 Gi task ends, a 2 Gi task fits again; the 24 Gi one still waits.
        let load = fleet_load(&roster, &placements[..4]);
        assert!(
            select_fleet_agent(&roster, &acme(), &PackageNeeds::default(), &small, &load).is_some()
        );
        assert!(
            select_fleet_agent(&roster, &acme(), &PackageNeeds::default(), &large, &load).is_none()
        );
    }

    /// The acceptance case: a `large` task never goes to `default`, and a task
    /// with no pool never goes to `large`, whatever room there is.
    #[test]
    fn a_large_task_never_lands_on_default_and_default_work_never_on_large() {
        let roster = vec![
            sized_agent("default-1", "default", 64, 64, 256),
            sized_agent("big-1", "large", 2, 8, 32),
        ];
        let none = FleetLoad::new();
        let large = demand("large", Some(4), Some(24));
        assert_eq!(
            select_fleet_agent(&roster, &acme(), &PackageNeeds::default(), &large, &none)
                .unwrap()
                .agent_id,
            "big-1"
        );
        let plain = TaskDemand::pool("default");
        assert_eq!(
            select_fleet_agent(&roster, &acme(), &PackageNeeds::default(), &plain, &none)
                .unwrap()
                .agent_id,
            "default-1"
        );
        // The large agent is full: the large task waits; it does not spill
        // onto the default agent, which has room for it.
        let load = fleet_load(&roster, &[placed("big-1", Some(4), Some(24))]);
        assert!(
            select_fleet_agent(&roster, &acme(), &PackageNeeds::default(), &large, &load).is_none()
        );
        // No agent of the pool at all: the same.
        let only_default = vec![sized_agent("default-1", "default", 64, 64, 256)];
        assert!(
            select_fleet_agent(
                &only_default,
                &acme(),
                &PackageNeeds::default(),
                &large,
                &none
            )
            .is_none()
        );
    }

    /// The acceptance case: with no request, and with agents that report no
    /// totals, the selection is the same as before requests. The agent with the
    /// most free slots wins, and an agent is full at its slot count.
    #[test]
    fn no_request_and_no_totals_behaves_as_before() {
        let mut busy = pool_agent("busy", 4, None);
        busy.available_capacity = 1;
        let roster = vec![
            busy,
            pool_agent("idle", 4, None),
            pool_agent("small", 2, None),
        ];
        let plain = TaskDemand::pool("default");
        assert_eq!(
            select_fleet_agent(
                &roster,
                &acme(),
                &PackageNeeds::default(),
                &plain,
                &FleetLoad::new()
            )
            .unwrap()
            .agent_id,
            "idle"
        );
        // A request is not compared with an agent that reports no totals.
        let asks = demand("default", Some(64), Some(512));
        assert_eq!(
            select_fleet_agent(
                &roster,
                &acme(),
                &PackageNeeds::default(),
                &asks,
                &FleetLoad::new()
            )
            .unwrap()
            .agent_id,
            "idle"
        );
        // Full at the slot count: four placed tasks fill a 4-slot agent.
        let one = vec![pool_agent("only", 4, None)];
        let four: Vec<FleetPlacement> = (0..4).map(|_| placed("only", None, None)).collect();
        let load = fleet_load(&one, &four);
        assert_eq!(
            load["only"],
            AgentLoad {
                tasks: 4,
                cpu_millis: 0,
                memory_bytes: 0
            }
        );
        assert!(
            select_fleet_agent(&one, &acme(), &PackageNeeds::default(), &plain, &load).is_none()
        );
    }

    /// A task with no request counts as the share of one slot of an agent that
    /// reports totals. Thus such an agent holds exactly its slot count of these
    /// tasks. A task with a request sees the room that they took.
    #[test]
    fn a_task_with_no_request_counts_as_one_slots_share() {
        assert_eq!(charge(None, Some(32 * GI), 4), 8 * GI);
        assert_eq!(charge(Some(2 * GI), Some(32 * GI), 4), 2 * GI);
        assert_eq!(charge(Some(2 * GI), None, 4), 0);
        assert_eq!(charge(None, None, 4), 0);
        assert_eq!(
            charge(None, Some(32 * GI), 0),
            32 * GI,
            "no division by zero"
        );

        let roster = vec![sized_agent("a", "default", 4, 4, 32)];
        let plain = TaskDemand::pool("default");
        let (chosen, placements) = place_all(&roster, &[plain; 5]);
        assert_eq!(chosen.iter().filter(|c| c.is_some()).count(), 4);
        assert_eq!(chosen[4], None);
        assert_eq!(
            fleet_load(&roster, &placements)["a"],
            AgentLoad {
                tasks: 4,
                cpu_millis: 4000,
                memory_bytes: 32 * GI
            }
        );

        // Two tasks with no request hold 16 Gi: a 24 Gi task does not fit,
        // a 16 Gi task does.
        let load = fleet_load(&roster, &[placed("a", None, None), placed("a", None, None)]);
        assert!(!fits(
            &roster[0],
            &load["a"],
            &demand("default", None, Some(24))
        ));
        assert!(fits(
            &roster[0],
            &load["a"],
            &demand("default", None, Some(16))
        ));
    }

    /// The slot count stays an upper limit. Small requests do not put more tasks
    /// on an agent than its max concurrency. The agent's own heartbeat figure
    /// counts too.
    #[test]
    fn the_slot_count_stays_an_upper_cap() {
        let roster = vec![sized_agent("a", "default", 2, 64, 256)];
        let tiny = demand("default", Some(1), Some(1));
        let (chosen, _) = place_all(&roster, &[tiny, tiny, tiny]);
        assert_eq!(chosen[2], None, "two slots, two tasks");

        // The agent says it is full (work the server does not count, such as
        // reactors): nothing is placed, whatever the memory says.
        let mut full = sized_agent("a", "default", 2, 64, 256);
        full.available_capacity = 0;
        assert!(
            select_fleet_agent(
                &[full],
                &acme(),
                &PackageNeeds::default(),
                &tiny,
                &FleetLoad::new()
            )
            .is_none()
        );
    }

    /// The packing of CPU is the same as of memory.
    #[test]
    fn a_task_that_does_not_fit_in_cpu_waits() {
        let roster = vec![sized_agent("a", "default", 8, 4, 64)];
        let load = fleet_load(&roster, &[placed("a", Some(3), Some(1))]);
        assert!(!fits(
            &roster[0],
            &load["a"],
            &demand("default", Some(2), Some(1))
        ));
        assert!(fits(
            &roster[0],
            &load["a"],
            &demand("default", Some(1), Some(1))
        ));
    }

    /// The placement rule: of the agents where the task fits, the agent with the
    /// least free memory wins. Then the most free slots win, then the lowest id.
    #[test]
    fn the_agent_with_the_least_free_memory_that_still_fits_wins() {
        let roster = vec![
            sized_agent("empty", "large", 8, 16, 32),
            sized_agent("half", "large", 8, 16, 32),
            sized_agent("nearly-full", "large", 8, 16, 32),
        ];
        let load = fleet_load(
            &roster,
            &[
                placed("half", Some(1), Some(16)),
                placed("nearly-full", Some(1), Some(28)),
            ],
        );
        let pick = |gi: u64| {
            select_fleet_agent(
                &roster,
                &acme(),
                &PackageNeeds::default(),
                &demand("large", Some(1), Some(gi)),
                &load,
            )
            .map(|a| a.agent_id.as_str())
        };
        // 2 Gi fits everywhere: it goes where the least is free.
        assert_eq!(pick(2), Some("nearly-full"));
        // 8 Gi does not fit there: the next fullest.
        assert_eq!(pick(8), Some("half"));
        // 24 Gi only fits on the empty one, which the small tasks left alone.
        assert_eq!(pick(24), Some("empty"));
        assert_eq!(pick(40), None);

        // Equal free memory: the most free slots, then the lowest id.
        let mut fewer_slots = sized_agent("b-fewer-slots", "large", 8, 16, 32);
        fewer_slots.available_capacity = 3;
        let tie = vec![
            fewer_slots,
            sized_agent("c-twin", "large", 8, 16, 32),
            sized_agent("a-twin", "large", 8, 16, 32),
        ];
        let chosen = select_fleet_agent(
            &tie,
            &acme(),
            &PackageNeeds::default(),
            &demand("large", Some(1), Some(2)),
            &FleetLoad::new(),
        )
        .unwrap();
        assert_eq!(chosen.agent_id, "a-twin");
    }

    /// An agent that reports no memory total comes after the agents that report
    /// one. Only its slots limit it.
    #[test]
    fn an_agent_with_no_totals_is_packed_by_slots_and_ranks_last() {
        let roster = vec![
            pool_agent("by-hand", 64, Some("large")),
            sized_agent("sized", "large", 2, 8, 32),
        ];
        let d = demand("large", Some(1), Some(24));
        let none = FleetLoad::new();
        assert_eq!(
            select_fleet_agent(&roster, &acme(), &PackageNeeds::default(), &d, &none)
                .unwrap()
                .agent_id,
            "sized"
        );
        // The sized agent is full: the task goes to the one with no totals.
        let load = fleet_load(&roster, &[placed("sized", Some(1), Some(24))]);
        assert_eq!(
            select_fleet_agent(&roster, &acme(), &PackageNeeds::default(), &d, &load)
                .unwrap()
                .agent_id,
            "by-hand"
        );
    }

    /// The race rule: two replicas each place a 24 Gi task on the last free
    /// memory of one agent. Each writes its placement and reads the load again.
    /// The load is over the agent's total, so each replica that reads it takes its
    /// placement back. The agent never keeps both tasks.
    #[test]
    fn two_replicas_on_the_last_free_memory_do_not_both_keep_the_agent() {
        let roster = vec![sized_agent("big-1", "large", 8, 16, 32)];
        let agent = &roster[0];
        let large = demand("large", Some(1), Some(24));

        // Both replicas read the same empty load and both pick the agent.
        let before = FleetLoad::new();
        assert!(
            select_fleet_agent(&roster, &acme(), &PackageNeeds::default(), &large, &before)
                .is_some()
        );
        let a = placed("big-1", Some(1), Some(24));
        let b = placed("big-1", Some(1), Some(24));

        // Replica A wrote and read before B wrote: A keeps the agent.
        let seen_by_a = fleet_load(&roster, std::slice::from_ref(&a));
        assert!(!over_committed(agent, &seen_by_a["big-1"]));
        // Replica B wrote second: it sees both placements and withdraws.
        let seen_by_b = fleet_load(&roster, &[a.clone(), b.clone()]);
        assert!(over_committed(agent, &seen_by_b["big-1"]));
        // After B took its placement back, the agent holds one 24 Gi task.
        let after = fleet_load(&roster, std::slice::from_ref(&a));
        assert_eq!(after["big-1"].memory_bytes, 24 * GI);
        assert!(!over_committed(agent, &after["big-1"]));

        // Both wrote before either read: both see 48 Gi and both withdraw.
        // The agent holds neither, and both tasks wait for the next try.
        let both = fleet_load(&roster, &[a, b]);
        assert_eq!(both["big-1"].memory_bytes, 48 * GI);
        assert!(over_committed(agent, &both["big-1"]));
    }

    /// The check after a placement also covers the slot count and CPU. An agent
    /// with no totals is over only by its slot count.
    #[test]
    fn over_committed_covers_slots_cpu_and_memory() {
        let sized = sized_agent("a", "default", 2, 4, 32);
        let load = |tasks, cpus: u64, gi: u64| AgentLoad {
            tasks,
            cpu_millis: cpus * 1000,
            memory_bytes: gi * GI,
        };
        assert!(
            !over_committed(&sized, &load(2, 4, 32)),
            "exactly full is not over"
        );
        assert!(over_committed(&sized, &load(3, 1, 1)));
        assert!(over_committed(&sized, &load(1, 5, 1)));
        assert!(over_committed(&sized, &load(1, 1, 33)));
        let by_hand = pool_agent("b", 2, None);
        assert!(!over_committed(&by_hand, &load(2, 999, 999)));
        assert!(over_committed(&by_hand, &load(3, 0, 0)));
    }

    /// The load has no placement on an agent that is no longer live.
    #[test]
    fn the_load_leaves_out_agents_that_are_gone() {
        let roster = vec![sized_agent("here", "default", 4, 4, 32)];
        let load = fleet_load(
            &roster,
            &[placed("here", None, Some(2)), placed("gone", None, Some(2))],
        );
        assert_eq!(load.len(), 1);
        assert_eq!(load["here"].tasks, 1);
    }

    /// The demand of a task comes from its declared placement.
    #[test]
    fn a_demand_is_read_from_the_tasks_placement() {
        let placement = cloacina_api_types::TaskPlacement {
            pool: Some("large".to_string()),
            cpu: Some("500m".to_string()),
            memory: Some("32Gi".to_string()),
            ..Default::default()
        };
        assert_eq!(
            TaskDemand::of(&placement),
            TaskDemand {
                pool: "large",
                cpu_millis: Some(500),
                memory_bytes: Some(32 * GI)
            }
        );
        let nothing = cloacina_api_types::TaskPlacement::default();
        assert_eq!(TaskDemand::of(&nothing), TaskDemand::pool("default"));
    }
}
