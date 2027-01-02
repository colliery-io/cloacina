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

//! Polls of poll triggers, sent to the agents of the tenant (CLOACINA-T-1077).
//!
//! A server that loads packages from their metadata runs no tenant code
//! (CLOACINA-A-0019). Thus the code of a poll trigger runs on an agent of its
//! tenant. The scheduler of the tenant's runner decides that a poll is due. It
//! polls a `DispatchedTrigger`, which asks this dispatcher. The dispatcher:
//!
//! 1. reads the active build of the package in the tenant's schema;
//! 2. selects a live agent of the tenant in pool `default`. The agent must
//!    have a free slot, an architecture that can run the build, and the
//!    capability `job:poll`. An agent of a release before poll packets
//!    registers no capability, and never gets a poll;
//! 3. registers a wait for the agent's report on the `FleetCoordinator`
//!    under a new poll id, and adds a [`PollWorkPacket`] to the delivery
//!    outbox;
//! 4. reads the report as fire (with the trigger's context) or skip.
//!
//! The packet holds the last cursor of the trigger, and the report brings
//! back the agent's next cursor (CLOACINA-T-1309). The scheduler saves the
//! cursor only from an answer that this wait got. Thus a late report saves no
//! cursor.
//!
//! These are errors of the poll: no agent, no answer in time, a refusal, or
//! the error of the trigger. The scheduler records the error on the schedule
//! row and fires nothing. A late report finds no wait and changes nothing. A
//! packet can get to an agent after the server stopped its wait. The agent
//! does not run that packet (`not_after_unix_ms`). The poll never runs in
//! this process.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use cloacina::cloacina_workflow::{TriggerError, TriggerResult};
use cloacina::database::universal_types::UniversalUuid;
use cloacina::fleet::{
    POLL_JOB_CAPABILITY, POLL_PACKET_KIND, PollFailure, PollWorkPacket, poll_answer_from_outcome,
};
use cloacina::models::delivery_outbox::NewDeliveryOutbox;
use cloacina::trigger::{PollDispatcher, PollRequest};
use cloacina_fleet_protocol::{AGENT_PROTOCOL_VERSION, AGENT_RECIPIENT_PREFIX, ArtifactRef};
use cloacina_service_dal::FleetAgent;
use tracing::{debug, info, warn};

use crate::autoscaler::limit::NO_ANSWER;

use crate::agent_registry::{
    AgentRegistry, FleetLoad, TaskDemand, capable_of, is_in, job_wait_reason, select_fleet_agent,
};
use crate::fleet_coordinator::FleetCoordinator;
use crate::package_needs::PackageNeeds;
use crate::reactor_assigner::ReactorAssigner;
use cloacina_service_dal::ServiceDal;
use cloacina_service_dal::reactor_assignments::ReactorAssignment;

/// How long the server waits for the answer past the time limit of the poll.
/// The agent starts the clock after it took the packet and loaded the
/// package. Its report also needs a moment to arrive.
pub const POLL_ANSWER_GRACE: Duration = Duration::from_secs(10);

/// The default of `--fleet-poll-timeout-s`: how long an agent lets one poll
/// run. The same as the in-process poll limit of the scheduler.
pub const DEFAULT_POLL_TIMEOUT_SECONDS: u64 = 30;

/// The longest time that an agent lets one poll run, for a trigger with a
/// `poll_timeout` of its own (CLOACINA-T-1495). The value comes from the
/// package of a tenant, and a poll holds a slot of an agent.
pub const MAX_TRIGGER_POLL_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

static POLL_TIMEOUT_SECONDS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(DEFAULT_POLL_TIMEOUT_SECONDS);

/// Sets the time that an agent lets one poll run (`--fleet-poll-timeout-s`).
/// The server calls it once at start, before it makes the runners. The
/// function refuses 0.
///
/// # Errors
///
/// Returns a message when `seconds` is 0 or above `u32::MAX`.
pub fn set_poll_timeout_seconds(seconds: u64) -> Result<(), String> {
    if seconds == 0 || seconds > u32::MAX as u64 {
        return Err(format!(
            "--fleet-poll-timeout-s must be between 1 and {} seconds, got {seconds}",
            u32::MAX
        ));
    }
    POLL_TIMEOUT_SECONDS.store(seconds, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// The time that an agent lets one poll run, as the server set it at start.
pub fn poll_timeout() -> Duration {
    Duration::from_secs(POLL_TIMEOUT_SECONDS.load(std::sync::atomic::Ordering::Relaxed))
}

/// Sends each poll of a tenant's poll triggers to an agent of the tenant.
pub struct FleetPollDispatcher {
    /// The tenant's DAL: the package builds.
    dal: cloacina::dal::DAL,
    /// The admin DAL: the delivery outbox is server-wide.
    outbox_dal: cloacina::dal::DAL,
    agent_registry: Arc<AgentRegistry>,
    coordinator: Arc<FleetCoordinator>,
    delivery_wake: cloacina::delivery::WakeHandle,
    /// How long an agent lets one poll run.
    poll_timeout: Duration,
}

/// Why a poll got no answer, as the label of
/// `cloacina_fleet_polls_missed_total`. Gives the message back.
fn missed_reason(reason: &'static str, message: String) -> String {
    metrics::counter!("cloacina_fleet_polls_missed_total", "reason" => reason).increment(1);
    metrics::counter!("cloacina_fleet_polls_total", "answer" => "missed").increment(1);
    message
}

/// The agents of a roster that can run poll packets of poll triggers.
#[cfg(test)]
pub(crate) fn poll_capable(live: &[FleetAgent]) -> Vec<FleetAgent> {
    capable_of(live, POLL_JOB_CAPABILITY)
}

/// The reason of a poll trigger's poll that found no agent to take it.
fn no_agent_reason(target: &PollRequest, live: &[FleetAgent], needs: &PackageNeeds) -> String {
    let why = job_wait_reason(
        "poll",
        POLL_JOB_CAPABILITY,
        live,
        &Some(target.tenant_id.as_str().to_string()),
        needs,
        &TaskDemand::pool(cloacina_api_types::DEFAULT_AGENT_POOL),
    );
    format!(
        "poll of trigger '{}' (package '{}') not run: {}. A poll trigger runs on the tenant's \
         agents; the fleet keeps one agent for a tenant with a poll trigger",
        target.trigger_name,
        target.package_name.as_str(),
        why.message
    )
}

/// The packet of one poll, with the trigger's last cursor (CLOACINA-T-1309).
#[allow(clippy::too_many_arguments)]
pub(crate) fn poll_work_packet(
    poll_id: UniversalUuid,
    request: &PollRequest,
    agent_tenant: Option<String>,
    artifact: ArtifactRef,
    language: String,
    poll_timeout: Duration,
    not_after_unix_ms: i64,
    cursor: Option<serde_json::Value>,
) -> PollWorkPacket {
    PollWorkPacket {
        protocol_version: AGENT_PROTOCOL_VERSION,
        poll_id: poll_id.0.to_string(),
        trigger_name: request.trigger_name.clone(),
        workflow_name: request.workflow_name.clone(),
        package_name: request.package_name.clone(),
        artifact,
        timeout_seconds: poll_timeout.as_secs().clamp(1, u32::MAX as u64) as u32,
        tenant_id: agent_tenant,
        language: Some(language),
        not_after_unix_ms: Some(not_after_unix_ms),
        cursor,
    }
}

impl FleetPollDispatcher {
    /// Makes the dispatcher on the tenant DAL `dal` and the admin DAL `outbox_dal`.
    /// `poll_timeout` is the time that an agent lets one poll run.
    pub fn new(
        dal: cloacina::dal::DAL,
        outbox_dal: cloacina::dal::DAL,
        agent_registry: Arc<AgentRegistry>,
        coordinator: Arc<FleetCoordinator>,
        delivery_wake: cloacina::delivery::WakeHandle,
        poll_timeout: Duration,
    ) -> Self {
        Self {
            dal,
            outbox_dal,
            agent_registry,
            coordinator,
            delivery_wake,
            poll_timeout: poll_timeout.max(Duration::from_secs(1)),
        }
    }

    /// How long the server waits for the agent's answer.
    fn answer_wait(&self) -> Duration {
        self.poll_timeout + POLL_ANSWER_GRACE
    }

    /// The time an agent lets one poll of `target` run.
    fn poll_timeout_of(&self, target: &PollRequest) -> Duration {
        poll_timeout_for(target, self.poll_timeout)
    }
}

/// The time an agent lets one poll of `target` run: the `poll_timeout` of the
/// trigger, else `server_limit`. The agent counts whole seconds, so a part of
/// a second counts as one. The maximum is [`MAX_TRIGGER_POLL_TIMEOUT`].
pub(crate) fn poll_timeout_for(target: &PollRequest, server_limit: Duration) -> Duration {
    match target.poll_timeout {
        Some(limit) if limit >= MAX_TRIGGER_POLL_TIMEOUT => MAX_TRIGGER_POLL_TIMEOUT,
        Some(limit) => {
            let part = u64::from(limit.subsec_nanos() > 0);
            Duration::from_secs((limit.as_secs() + part).max(1))
        }
        None => server_limit,
    }
}

#[async_trait]
impl PollDispatcher for FleetPollDispatcher {
    async fn poll(&self, request: &PollRequest) -> Result<TriggerResult, TriggerError> {
        Ok(self.poll_with_cursor(request, None).await?.0)
    }

    async fn poll_with_cursor(
        &self,
        request: &PollRequest,
        cursor: Option<serde_json::Value>,
    ) -> Result<(TriggerResult, Option<serde_json::Value>), TriggerError> {
        let report = self
            .send_poll(request, cursor.clone())
            .await
            .map_err(|message| TriggerError::PollError { message })?;
        match poll_answer_from_outcome(report.outcome, cursor) {
            Ok((result, next)) => {
                let answer = if result.should_fire() { "fire" } else { "skip" };
                metrics::counter!("cloacina_fleet_polls_total", "answer" => answer).increment(1);
                debug!(
                    trigger = %request.trigger_name,
                    agent_id = %report.agent_id,
                    duration_ms = report.duration_ms,
                    answer,
                    "fleet: poll answered"
                );
                Ok((result, next))
            }
            Err(failure) => Err(TriggerError::PollError {
                message: self.failure_reason(request, &report.agent_id, failure),
            }),
        }
    }

    fn wait(&self) -> Duration {
        // The lookups and the enqueue before the answer wait take a moment.
        self.answer_wait() + Duration::from_secs(5)
    }

    fn wait_for(&self, request: &PollRequest) -> Duration {
        self.poll_timeout_of(request) + POLL_ANSWER_GRACE + Duration::from_secs(5)
    }
}

impl FleetPollDispatcher {
    /// The reason of an answer the server cannot use, counted.
    fn failure_reason(&self, target: &PollRequest, agent_id: &str, failure: PollFailure) -> String {
        let what = format!("trigger '{}'", target.trigger_name);
        match failure {
            PollFailure::TriggerFailed(message) => {
                metrics::counter!("cloacina_fleet_polls_total", "answer" => "failed").increment(1);
                format!("{what} failed on agent {agent_id}: {message}")
            }
            failure @ PollFailure::Refused { .. } => missed_reason(
                "refused",
                format!("poll of {what} not run by agent {agent_id}: {failure}"),
            ),
            failure @ PollFailure::BadAnswer(_) => missed_reason(
                "bad_answer",
                format!("poll of {what} on agent {agent_id}: {failure}"),
            ),
        }
    }

    /// Send one poll to an agent of the tenant and wait for its report. `Err`:
    /// no report, with the reason, counted as missed. `cursor`: the
    /// trigger's last cursor, for the packet.
    async fn send_poll(
        &self,
        target: &PollRequest,
        cursor: Option<serde_json::Value>,
    ) -> Result<cloacina_fleet_protocol::AgentResultRequest, String> {
        let what = format!("trigger '{}'", target.trigger_name);
        let package_name = target.package_name.as_str().to_string();
        // CLOACINA-T-1793: with no answer on the builds for each platform, no
        // agent is the right one. The next interval polls again.
        let builds_unread = |e: cloacina::registry::error::RegistryError| {
            missed_reason(
                "no_build",
                format!(
                    "poll of {what} not run: the builds of package '{package_name}' for each \
                     platform could not be read: {e}"
                ),
            )
        };
        // 1. The active build of the package, in the tenant's schema.
        let active = match self
            .dal
            .workflow_packages()
            .get_active_dispatch(&package_name, None)
            .await
        {
            Ok(Some(active)) => active,
            Ok(None) => {
                return Err(missed_reason(
                    "no_build",
                    format!("poll of {what} not run: package '{package_name}' has no active build"),
                ));
            }
            Err(e) => {
                return Err(missed_reason(
                    "no_build",
                    format!(
                        "poll of {what} not run: the build of package '{package_name}' could \
                         not be read: {e}"
                    ),
                ));
            }
        };
        let interpreted = active.language.eq_ignore_ascii_case("python");
        // CLOACINA-T-1201: the primary is built for the target of its
        // compiler, not this server's.
        let primary_target = active.primary_build_target();
        let needs = PackageNeeds::read(&self.dal, &package_name, &active)
            .await
            .map_err(builds_unread)?;

        // 2. An agent of the tenant that can run this poll.
        let live = self.agent_registry.live_agents().await.map_err(|e| {
            missed_reason(
                "no_agent",
                format!("poll of {what} not run: the fleet roster could not be read: {e}"),
            )
        })?;
        let capable = capable_of(&live, POLL_JOB_CAPABILITY);
        let tenant = Some(target.tenant_id.as_str().to_string());
        let Some(agent) = select_fleet_agent(
            &capable,
            &tenant,
            &needs,
            // A poll names no pool and has no request: the pool `default`,
            // packed by free slots.
            &TaskDemand::pool(cloacina_api_types::DEFAULT_AGENT_POOL),
            &FleetLoad::new(),
        ) else {
            return Err(missed_reason(
                "no_agent",
                no_agent_reason(target, &live, &needs),
            ));
        };
        let agent_id = agent.agent_id.clone();

        // The build of the agent's target when there is one, else the
        // primary, stamped with the target each was built for.
        let (digest, build_target_triple) = if interpreted {
            (active.content_hash.clone(), agent.target_triple.clone())
        } else {
            match self
                .dal
                .workflow_packages()
                .get_artifact_digest_for_target(
                    &package_name,
                    &active.version,
                    &agent.target_triple,
                )
                .await
                .map_err(builds_unread)?
            {
                Some(arch_digest) => (arch_digest, agent.target_triple.clone()),
                None => (active.content_hash.clone(), primary_target),
            }
        };

        // 3. Wait before the enqueue, so a fast agent cannot answer first.
        let poll_id = UniversalUuid::new_v4();
        let rx = self.coordinator.register_dispatch(
            poll_id,
            cloacina::security::ownership::DispatchTarget {
                tenant_id: agent.tenant_id.clone(),
                agent_id: agent_id.clone(),
                dispatch_id: None,
            },
        );
        let poll_timeout = self.poll_timeout_of(target);
        let wait = poll_timeout + POLL_ANSWER_GRACE;
        let not_after = chrono::Utc::now()
            + chrono::Duration::from_std(wait).unwrap_or(chrono::Duration::seconds(60));
        let artifact = ArtifactRef {
            fetch_url: format!("/v1/agent/artifact/{digest}"),
            digest,
            build_target_triple,
        };
        let packet = poll_work_packet(
            poll_id,
            target,
            agent.tenant_id.clone(),
            artifact,
            active.language.clone(),
            poll_timeout,
            not_after.timestamp_millis(),
            cursor,
        );
        let payload = match serde_json::to_vec(&packet) {
            Ok(p) => p,
            Err(e) => {
                self.coordinator.cancel(poll_id);
                return Err(missed_reason(
                    "enqueue",
                    format!("serialize the poll packet: {e}"),
                ));
            }
        };
        let row = NewDeliveryOutbox {
            recipient: format!("{AGENT_RECIPIENT_PREFIX}{agent_id}"),
            kind: POLL_PACKET_KIND.to_string(),
            tenant_id: agent.tenant_id.clone(),
            payload,
        };
        match self.outbox_dal.delivery_outbox().enqueue(row).await {
            Ok(row) => self.coordinator.packet_enqueued(poll_id, row.id),
            Err(e) => {
                self.coordinator.cancel(poll_id);
                return Err(missed_reason(
                    "enqueue",
                    format!("poll of {what} not run: the packet could not be queued: {e}"),
                ));
            }
        }
        self.delivery_wake.wake();
        debug!(
            target = %what,
            agent_id = %agent_id,
            poll_id = %poll_id,
            "fleet: poll enqueued"
        );

        // 4. The report.
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(report)) => Ok(report),
            Ok(Err(_canceled)) => Err(missed_reason(
                "no_answer",
                format!("poll of {what}: the wait for agent {agent_id} ended before it answered"),
            )),
            Err(_elapsed) => {
                self.coordinator.cancel(poll_id);
                info!(
                    target = %what,
                    agent_id = %agent_id,
                    poll_id = %poll_id,
                    wait_s = wait.as_secs(),
                    "fleet: no answer to a poll in time; a later answer changes nothing"
                );
                Err(missed_reason(
                    "no_answer",
                    format!(
                        "poll of {what}: no answer from agent {agent_id} in {} s; nothing came \
                         of it, and a later answer is dropped",
                        wait.as_secs()
                    ),
                ))
            }
        }
    }
}

/// Whether one schema has code that polls on the tenant's agents: an
/// enabled, unpaused poll trigger (CLOACINA-T-1077). Read from the
/// database, so each replica that leads a tick sees the same answer.
///
/// # Errors
///
/// Returns the text of the database error when the read fails.
pub async fn schema_has_polls(dal: &cloacina::dal::DAL) -> Result<bool, String> {
    dal.schedule()
        .has_active_poll_triggers()
        .await
        .map_err(|e| e.to_string())
}

/// What the poll floor knows about the tenants in one tick.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PollFloor {
    /// The tenants that keep one agent, because their code runs on agents with
    /// no task to ask for one. That code is a poll trigger (CLOACINA-T-1077),
    /// or a reactor that runs in the graph runner (CLOACINA-A-0024).
    pub polls: std::collections::HashSet<String>,
    /// The tenants with a waiting reactor (CLOACINA-T-1795) or a poll trigger
    /// (CLOACINA-T-1878) whose packages have no build for the platform of a live
    /// agent. Their live agents are not enough, so the autoscaler keeps one agent
    /// more.
    pub wrong_platform: std::collections::HashSet<String>,
    /// The ids of the agents that the autoscaler counts as busy. They are the
    /// owners of the reactors, also before their first heartbeat says so. When
    /// only some agents of a tenant can run its polls, one of these is in it too.
    pub busy_agents: std::collections::HashSet<String>,
    /// The tenants whose schema the loop could not read (CLOACINA-T-1726). Such a
    /// tenant can have polls. Thus the tick changes no agent of it.
    pub unread: std::collections::HashSet<String>,
}

/// Reads the [`PollFloor`] of the fleet.
///
/// The fleet control loop reads this each tick, on the leader only, when the
/// server loads packages from their metadata. A tenant whose schema has such
/// code gets a floor of one agent in its pool `default`. Polls go to that
/// pool. Thus its polls have an agent to run on. A tenant without such code
/// keeps the configured floor and can scale to zero.
///
/// The read of one tenant can fail or get no answer. The tenant is then in
/// [`PollFloor::unread`], and the read goes on. This is also so for the builds
/// of a waiting reactor, which `reactors` reads. When some tenants in a row get
/// no answer, the read ends, and the remaining tenants are in it too.
///
/// # Errors
///
/// Returns the text of the error when the read of the reactors, of the live
/// agents, or of the list of the tenant schemas, fails. No answer in `limit` is an error too. The
/// caller then does not know which tenants have polls.
pub async fn read_poll_floor(
    admin: &cloacina::database::Database,
    tenants: &crate::tenant_databases::TenantDatabaseCache,
    agents: &AgentRegistry,
    reactors: Option<&ReactorAssigner>,
    limit: &crate::autoscaler::limit::StepLimit,
) -> Result<PollFloor, String> {
    let mut floor = PollFloor::default();
    let no_answer = || NO_ANSWER.to_string();
    // The reactors of every tenant are in one global table.
    let dal = cloacina::dal::DAL::new(admin.clone());
    let assignments = dal.reactor_assignments();
    let rows = limit
        .run("poll floor: read the reactors", assignments.list())
        .await
        .ok_or_else(no_answer)?
        .inspect_err(|e| warn!(error = %e, "poll floor: the reactor assignments could not be read"))
        .map_err(|e| e.to_string())?;
    floor.polls.extend(tenants_with_reactors(&rows));
    floor
        .busy_agents
        .extend(rows.iter().filter_map(|row| row.agent_id.clone()));
    if let Some(reactors) = reactors {
        read_wrong_platforms(&mut floor, &rows, reactors, limit).await;
    }
    let live = limit
        .run("poll floor: read the agents", agents.live_agents())
        .await
        .ok_or_else(no_answer)?
        .map_err(|e| e.to_string())?;
    let admin_api = cloacina::database::DatabaseAdmin::new(admin.clone());
    let mut schemas = limit
        .run(
            "poll floor: list the tenants",
            admin_api.list_tenant_schemas(),
        )
        .await
        .ok_or_else(no_answer)?
        .map_err(|e| e.to_string())?;
    // `public` lives in the admin schema.
    schemas.insert(0, "public".to_string());
    limit.start_pass(&mut schemas, |t| t);
    for tenant in schemas {
        if limit.gave_up() {
            floor.unread.insert(tenant);
            continue;
        }
        let polls = tenant_polls(admin, tenants, &tenant, &live);
        match limit.run_tenant("poll floor", &tenant, polls).await {
            Some(Ok(Some(polls))) => {
                floor.busy_agents.extend(polls.busy_agents);
                if polls.wrong_platform {
                    floor.wrong_platform.insert(tenant.clone());
                }
                floor.polls.insert(tenant);
            }
            Some(Ok(None)) => {}
            Some(Err(e)) => {
                warn!(tenant = %tenant, error = %e, "poll floor: the tenant could not be read; its agents stay as they are");
                floor.unread.insert(tenant);
            }
            None => {
                floor.unread.insert(tenant);
            }
        }
    }
    Ok(floor)
}

/// Finds the tenants with a waiting reactor of [`PollFloor::wrong_platform`]. The
/// tenant of a failed read goes to [`PollFloor::unread`].
async fn read_wrong_platforms(
    floor: &mut PollFloor,
    rows: &[ReactorAssignment],
    reactors: &ReactorAssigner,
    limit: &crate::autoscaler::limit::StepLimit,
) {
    let mut by_tenant: std::collections::BTreeMap<&str, Vec<&ReactorAssignment>> =
        std::collections::BTreeMap::new();
    for row in rows {
        by_tenant.entry(&row.tenant_id).or_default().push(row);
    }
    let mut by_tenant: Vec<_> = by_tenant.into_iter().collect();
    limit.start_pass(&mut by_tenant, |(tenant, _)| tenant);
    for (tenant, rows) in by_tenant {
        if limit.gave_up() {
            floor.unread.insert(tenant.to_string());
            continue;
        }
        let waits = reactors.waits_for_a_platform(&rows);
        match limit
            .run_tenant("poll floor: reactors", tenant, waits)
            .await
        {
            Some(Ok(true)) => {
                floor.wrong_platform.insert(tenant.to_string());
            }
            Some(Ok(false)) => {}
            Some(Err(e)) => {
                warn!(tenant = %tenant, error = %e, "poll floor: the reactors of the tenant could not be read; its agents stay as they are");
                floor.unread.insert(tenant.to_string());
            }
            None => {
                floor.unread.insert(tenant.to_string());
            }
        }
    }
}

/// What the live agents of a tenant mean for its polls (CLOACINA-T-1878).
#[derive(Debug, Default, PartialEq, Eq)]
struct TenantPolls {
    /// A package has no build for the platform of a live agent.
    wrong_platform: bool,
    /// The agents that must stay, because other agents of the tenant cannot run
    /// the polls.
    busy_agents: Vec<String>,
}

/// The polls of `tenant`, with the live agents of the fleet. `None` when its
/// schema has no poll trigger.
///
/// # Errors
///
/// Returns the text of the error when the function cannot read the database of
/// the tenant, its schedules or its packages.
async fn tenant_polls(
    admin: &cloacina::database::Database,
    tenants: &crate::tenant_databases::TenantDatabaseCache,
    tenant: &str,
    live: &[FleetAgent],
) -> Result<Option<TenantPolls>, String> {
    let db = tenants
        .resolve(tenant, admin)
        .await
        .map_err(|e| e.to_string())?;
    let dal = cloacina::dal::DAL::new(db);
    if !schema_has_polls(&dal).await? {
        return Ok(None);
    }
    let tenant = Some(tenant.to_string());
    let pool = cloacina_api_types::DEFAULT_AGENT_POOL;
    let here: Vec<FleetAgent> = live
        .iter()
        .filter(|a| is_in(a, &tenant, pool))
        .cloned()
        .collect();
    if here.is_empty() {
        return Ok(Some(TenantPolls::default()));
    }
    let needs = poll_needs(&dal).await?;
    Ok(Some(agents_for_polls(&tenant, &here, &needs)))
}

/// What an agent must have to run the polls of each package that has an active
/// poll trigger.
async fn poll_needs(dal: &cloacina::dal::DAL) -> Result<Vec<PackageNeeds>, String> {
    let triggers = dal.schedule().get_enabled_triggers().await;
    let active: std::collections::HashSet<String> = triggers
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter_map(|t| t.trigger_name)
        .collect();
    let packages = dal.workflow_packages();
    let declared = packages.poll_triggers_by_package().await;
    let mut needs = Vec::new();
    for (package, triggers) in declared.map_err(|e| e.to_string())? {
        if !triggers.iter().any(|t| active.contains(t)) {
            continue;
        }
        let build = packages.get_active_dispatch(&package, None).await;
        let Some(build) = build.map_err(|e| e.to_string())? else {
            continue;
        };
        let read = PackageNeeds::read(dal, &package, &build).await;
        needs.push(read.map_err(|e| e.to_string())?);
    }
    Ok(needs)
}

/// Whether the agents `here`, of the pool `default` of `tenant`, can run polls
/// with these needs. Pure.
///
/// With agents that can run the polls of a package and agents that cannot, one
/// that can must stay. It is the one that registered first.
fn agents_for_polls(
    tenant: &Option<String>,
    here: &[FleetAgent],
    needs: &[PackageNeeds],
) -> TenantPolls {
    let demand = TaskDemand::pool(cloacina_api_types::DEFAULT_AGENT_POOL);
    let capable = capable_of(here, POLL_JOB_CAPABILITY);
    let mut polls = TenantPolls::default();
    for needs in needs {
        let fitting = || capable.iter().filter(|a| needs.met_by(a));
        let Some(first) = fitting().min_by_key(|a| (a.registered_at.0, &a.agent_id)) else {
            let why = job_wait_reason("poll", POLL_JOB_CAPABILITY, here, tenant, needs, &demand);
            polls.wrong_platform |= why.code == cloacina_api_types::TaskWaitReason::PLATFORM;
            continue;
        };
        let stays = fitting().any(|a| polls.busy_agents.contains(&a.agent_id));
        if fitting().count() < here.len() && !stays {
            polls.busy_agents.push(first.agent_id.clone());
        }
    }
    polls
}

/// The tenants with a reactor that can run: its spec has a package. A spec that
/// does not parse counts as a reactor, so its tenant keeps its agent
/// (CLOACINA-T-1791).
pub fn tenants_with_reactors(rows: &[ReactorAssignment]) -> std::collections::HashSet<String> {
    rows.iter()
        .filter(|row| {
            cloacina::reactor::host::ReactorSpec::from_json(&row.spec)
                .map_or(true, |spec| spec.runnable())
        })
        .map(|row| row.tenant_id.clone())
        .collect()
}

/// The floor of a tenant's agent count (CLOACINA-T-1077): at least one for a
/// tenant with a poll trigger or a reactor, else the configured floor.
pub fn tenant_floor(configured_floor: u32, has_polls: bool) -> u32 {
    if has_polls {
        configured_floor.max(1)
    } else {
        configured_floor
    }
}

/// The min and the max of the pool `default` of a tenant. The floor holds also
/// over a tenant limit below it.
///
/// `wrong_platform`: a reactor or a poll of the tenant waits, because no live
/// agent runs on a platform of its packages ([`PollFloor::wrong_platform`]). These agents
/// do not count as the floor, so the min is one more when the limit permits it.
/// It is not more than that. The autoscaler cannot select the platform of an
/// agent, and the next one can be of the wrong platform too. When an agent can
/// run the work, the min goes back, and the idle agent goes.
pub fn default_pool_bounds(floor: u32, limit: u32, wrong_platform: bool) -> (u32, u32) {
    let max = limit.max(floor);
    let min = if wrong_platform { floor + 1 } else { floor };
    (min.min(max), max)
}

/// The counts that the actuator reconciles to, with the poll floor applied.
/// Each tenant whose code polls on agents gets at least one agent. This is
/// also true for a tenant with no desired count yet.
pub fn apply_poll_floor(
    mut desired: Vec<(String, u32)>,
    poll_tenants: &std::collections::HashSet<String>,
) -> Vec<(String, u32)> {
    for (tenant, want) in desired.iter_mut() {
        if poll_tenants.contains(tenant) {
            *want = (*want).max(1);
        }
    }
    let mut missing: Vec<&String> = poll_tenants
        .iter()
        .filter(|t| !desired.iter().any(|(d, _)| d == *t))
        .collect();
    missing.sort();
    for tenant in missing {
        desired.push((tenant.clone(), 1));
    }
    desired
}

/// Describe the metrics of the poll dispatch. Called once at server start.
pub fn describe_metrics() {
    metrics::describe_counter!(
        "cloacina_fleet_polls_total",
        "Polls of poll triggers (CLOACINA-T-1077) sent to agents, by `answer`: `fire`, \
         `skip`, `failed` (the code returned an error on the agent) or `missed` (no answer: \
         see cloacina_fleet_polls_missed_total)."
    );
    metrics::describe_counter!(
        "cloacina_fleet_polls_missed_total",
        "Polls of poll triggers that got no answer, by `reason`: `no_build`, `no_agent`, \
         `enqueue`, `no_answer`, `refused` or `bad_answer`. Nothing fires; the next interval \
         polls again."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_poll_floor_tenants",
        "Tenants held at one agent or more because they have a poll trigger or a reactor, \
         as read on the last tick of the fleet loop (CLOACINA-T-1077, CLOACINA-A-0024). Set \
         only by the replica that led the tick."
    );
    metrics::describe_counter!(
        "cloacina_trigger_polls_total",
        "Polls of poll triggers by the scheduler, by `outcome`: `fire`, `skip`, `error` (no \
         answer, or the trigger's error) or `in_flight` (an interval skipped because the \
         last poll still runs). CLOACINA-T-1077."
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_registry::test_fleet_agent;
    use cloacina_fleet_protocol::host_target_triple;

    fn request() -> PollRequest {
        PollRequest {
            tenant_id: "acme".into(),
            package_name: "inbox".into(),
            package_version: "1.0.0".into(),
            trigger_name: "watch_inbox".into(),
            workflow_name: "wf".into(),
            poll_timeout: None,
        }
    }

    fn agent(id: &str, tenant: &str, polls: bool) -> FleetAgent {
        let mut a = test_fleet_agent(id, 4, Some(tenant));
        a.target_triple = host_target_triple();
        if polls {
            a.capabilities.push(POLL_JOB_CAPABILITY.to_string());
        }
        a
    }

    /// The dispatcher selects only an agent of the poll's tenant that registered
    /// `job:poll`. An older agent never gets a poll.
    #[test]
    fn a_poll_goes_to_an_agent_of_the_tenant_that_can_run_polls() {
        let live = vec![
            agent("old", "acme", false),
            agent("other-tenant", "globex", true),
            agent("new", "acme", true),
        ];
        let capable = poll_capable(&live);
        let picked = select_fleet_agent(
            &capable,
            &Some("acme".to_string()),
            &PackageNeeds::default(),
            &TaskDemand::pool(cloacina_api_types::DEFAULT_AGENT_POOL),
            &FleetLoad::new(),
        )
        .expect("an agent");
        assert_eq!(picked.agent_id, "new");

        let only_old = vec![agent("old", "acme", false)];
        assert!(
            select_fleet_agent(
                &poll_capable(&only_old),
                &Some("acme".to_string()),
                &PackageNeeds::default(),
                &TaskDemand::pool(cloacina_api_types::DEFAULT_AGENT_POOL),
                &FleetLoad::new(),
            )
            .is_none()
        );
    }

    #[test]
    fn the_no_agent_reason_says_what_is_missing() {
        let any = PackageNeeds::default();
        let r = no_agent_reason(&request(), &[], &any);
        assert!(r.contains("no live agent of tenant acme"), "{r}");
        assert!(r.contains("'watch_inbox'"), "{r}");
        let r = no_agent_reason(&request(), &[agent("old", "acme", false)], &any);
        assert!(r.contains("do not register the capability job:poll"), "{r}");
        let r = no_agent_reason(&request(), &[agent("new", "acme", true)], &any);
        assert!(r.contains("have no free slot"), "{r}");
        // CLOACINA-T-1795: no agent of the right platform is not "full".
        let arm = PackageNeeds::built_for(&["other-platform"]);
        let r = no_agent_reason(&request(), &[agent("new", "acme", true)], &arm);
        assert!(r.contains("(package: other-platform; agents: "), "{r}");
    }

    /// CLOACINA-T-1306, CLOACINA-T-1495: a trigger with its own poll limit
    /// gets that limit, not the server's, and the scheduler waits for it. The
    /// limit is in whole seconds, and 24 hours is the maximum.
    #[test]
    fn a_trigger_with_its_own_poll_limit_gets_it() {
        let server = Duration::from_secs(30);
        let limit_of = |own: Option<Duration>| {
            let mut r = request();
            r.poll_timeout = own;
            poll_timeout_for(&r, server)
        };
        assert_eq!(limit_of(None), server);
        assert_eq!(
            limit_of(Some(Duration::from_secs(90))),
            Duration::from_secs(90)
        );
        assert_eq!(
            limit_of(Some(Duration::from_millis(1_500))),
            Duration::from_secs(2)
        );
        assert_eq!(
            limit_of(Some(Duration::from_millis(1))),
            Duration::from_secs(1)
        );
        assert_eq!(limit_of(Some(Duration::MAX)), MAX_TRIGGER_POLL_TIMEOUT);
    }

    #[test]
    fn the_packet_carries_the_trigger_the_limit_and_the_end_of_the_wait() {
        let id = UniversalUuid::new_v4();
        let packet = poll_work_packet(
            id,
            &request(),
            Some("acme".into()),
            ArtifactRef {
                digest: "abc".into(),
                fetch_url: "/v1/agent/artifact/abc".into(),
                build_target_triple: host_target_triple(),
            },
            "rust".into(),
            Duration::from_secs(30),
            1_234,
            Some(serde_json::json!({"last_id": 7})),
        );
        assert_eq!(packet.poll_id, id.0.to_string());
        // CLOACINA-T-1309: the trigger's last cursor rides the packet.
        assert_eq!(packet.cursor, Some(serde_json::json!({"last_id": 7})));
        assert_eq!(packet.trigger_name, "watch_inbox");
        assert_eq!(packet.package_name, "inbox");
        assert_eq!(packet.timeout_seconds, 30);
        assert_eq!(packet.not_after_unix_ms, Some(1_234));
        assert_eq!(packet.tenant_id.as_deref(), Some("acme"));
        let wire: serde_json::Value =
            serde_json::from_slice(&serde_json::to_vec(&packet).unwrap()).unwrap();
        assert_eq!(wire["poll_id"], id.0.to_string());
        assert_eq!(wire["cursor"], serde_json::json!({"last_id": 7}));
    }

    /// The floor keeps one agent for a tenant with a poll trigger, also when the
    /// tenant has no desired count yet. The other tenants can scale to zero.
    #[test]
    fn a_tenant_with_a_poll_trigger_keeps_one_agent() {
        assert_eq!(tenant_floor(0, true), 1);
        assert_eq!(tenant_floor(0, false), 0);
        assert_eq!(tenant_floor(3, true), 3);

        let polls: std::collections::HashSet<String> =
            ["acme".to_string(), "initech".to_string()].into();
        let desired = apply_poll_floor(
            vec![
                ("acme".to_string(), 0),
                ("globex".to_string(), 0),
                ("big".to_string(), 5),
            ],
            &polls,
        );
        assert_eq!(
            desired,
            vec![
                ("acme".to_string(), 1),
                ("globex".to_string(), 0),
                ("big".to_string(), 5),
                ("initech".to_string(), 1),
            ]
        );
    }

    /// CLOACINA-T-1878: with agents that can run the polls and agents that cannot,
    /// one that can stays. An agent that runs no polls is not of the wrong
    /// platform.
    #[test]
    fn the_polls_keep_one_agent_that_can_run_them() {
        let tenant = Some("acme".to_string());
        let on = |id: &str, platform: &str, polls: bool| {
            let mut a = agent(id, "acme", polls);
            a.target_triple = platform.to_string();
            a
        };
        let arm = [PackageNeeds::built_for(&["arm"])];
        let two = [
            PackageNeeds::built_for(&["arm"]),
            PackageNeeds::built_for(&["arm", "x86"]),
        ];
        let (x86, old) = (on("x86", "x86", true), on("old", "arm", false));
        let (a, b) = (on("a", "arm", true), on("b", "arm", true));
        let wrong = |wrong_platform: bool, busy: &[&str]| TenantPolls {
            wrong_platform,
            busy_agents: busy.iter().map(|id| id.to_string()).collect(),
        };
        for (here, needs, expected) in [
            (vec![&x86], &arm[..], wrong(true, &[])),
            (vec![&old], &arm[..], wrong(false, &[])),
            (vec![&x86, &a], &arm[..], wrong(false, &["a"])),
            (vec![&x86, &a], &two[..], wrong(false, &["a"])),
            (vec![&a, &b], &two[..], wrong(false, &[])),
            (vec![&x86], &[], wrong(false, &[])),
        ] {
            let here: Vec<FleetAgent> = here.into_iter().cloned().collect();
            assert_eq!(agents_for_polls(&tenant, &here, needs), expected);
        }
    }

    /// CLOACINA-A-0024: a tenant with a reactor that can run keeps one agent,
    /// also with no poll trigger. A reactor without its packages holds nothing.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_tenant_with_a_reactor_keeps_one_agent() {
        use cloacina::reactor::host::{HostedReactorPart, ReactorSpec};

        let db = cloacina::database::test_database().await;
        let dal = cloacina::dal::DAL::new(db);
        assert!(!schema_has_polls(&dal).await.unwrap());

        let spec = ReactorSpec::default().with_part(HostedReactorPart {
            reactor_name: "rx".into(),
            package_name: "prices".into(),
            package_version: "1.0.0".into(),
            reactor: Some(cloacina::cloacina_workflow_plugin::ReactorPackageMetadata {
                name: "rx".into(),
                package_name: "prices".into(),
                reaction_mode: "when_any".into(),
                accumulators: Vec::new(),
                criteria_accumulators: Vec::new(),
                member: None,
            }),
            graph: None,
            accumulator_overrides: Vec::new(),
            entry_module: None,
        });
        let assignments = dal.reactor_assignments();
        assignments
            .insert_if_absent("acme", "rx", &spec.to_canonical_json().unwrap())
            .await
            .unwrap();
        let gone = spec.without_package("prices").to_canonical_json().unwrap();
        assignments
            .insert_if_absent("globex", "rx", &gone)
            .await
            .unwrap();

        let mut rows = assignments.list().await.unwrap();
        let held = tenants_with_reactors(&rows);
        assert_eq!(held, ["acme".to_string()].into());
        assert_eq!(
            apply_poll_floor(vec![("globex".to_string(), 0)], &held),
            vec![("globex".to_string(), 0), ("acme".to_string(), 1)]
        );

        // CLOACINA-T-1791: a spec that does not parse is not "no reactor".
        for row in rows.iter_mut().filter(|r| r.tenant_id == "globex") {
            row.spec = "not JSON".to_string();
        }
        assert!(tenants_with_reactors(&rows).contains("globex"));
    }
}
