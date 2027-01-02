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

//! Gives each reactor to an agent of its tenant (CLOACINA-T-1317,
//! CLOACINA-A-0024).
//!
//! Some servers run no tenant code in their process (no single trust). On
//! such a server, a reactor, its accumulators and its graphs run in one worker
//! process on an agent: the graph runner. This is the server's
//! [`ReactorHost`]. The reconciler gives it the parts of a loaded package. It
//! keeps one row per reactor in `reactor_assignments`, with the owner agent
//! and an epoch.
//!
//! **Placement.** A reactor needs an owner when its spec can run and it has
//! no live owner, or when its spec changed. The assigner then gives it to a
//! live agent of the tenant that registered [`REACTOR_JOB_CAPABILITY`]. One
//! update sets the agent and increases the epoch. It compares the epoch and
//! the spec.
//!
//! Each replica loads each package and runs the tick, so many replicas can try
//! at the same time. The replica whose update changed the row sends the start.
//! The start is an outbox row for the agent. The agent keeps it open while the
//! reactor runs (CLOACINA-A-0016).
//!
//! **A dead agent.** The sweep closes the open starts of the dead agent
//! ([`ReactorAssigner::close_starts_of`]). A start holds the epoch of its
//! owner. Thus it does not move to another agent with the other rows of the
//! dead agent. The next [`ReactorAssigner::tick`] gives each of its reactors to
//! a live agent, with a new epoch.
//!
//! **Events** (CLOACINA-T-1320). An event for an accumulator of a reactor is
//! an outbox row for the owner of the reactor. The kind of the row names the
//! reactor. When the reactor has no owner, the row is for a recipient that no
//! agent connects as, and it waits.
//!
//! A placement moves the open events of the reactor to the new owner. The
//! sweep holds the events of a dead agent before its other rows move. An event
//! can still get to an agent that is not the owner. The server then changes
//! its recipient just before it sends it (`routes::delivery_ws`).
//!
//! **A stop.** A reactor can leave an agent that is still live: its spec
//! changed, or no package declares it now. The agent then gets a cancel
//! packet with the stop id of the old start, and the assigner closes the old
//! start.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use cloacina::computation_graph::scheduler::TenantDals;
use cloacina::dal::unified::DAL;
use cloacina::dal::unified::workflow_packages::DispatchPackage;
use cloacina::fleet::{
    REACTOR_JOB_CAPABILITY, REACTOR_PACKET_KIND, ReactorEventPacket, ReactorPackagePart,
    ReactorStartPacket, reactor_command_kind, reactor_event_kind, reactor_hold_recipient,
    reactor_stop_id,
};
use cloacina::models::delivery_outbox::NewDeliveryOutbox;
use cloacina::reactor::host::{HostedReactorPart, ReactorHost, ReactorSpec};
use cloacina::reactor::limits::ReactorLimits;
use cloacina_fleet_protocol::{AGENT_RECIPIENT_PREFIX, ArtifactRef};
use cloacina_service_dal::fleet_agents::FleetAgent;
use cloacina_service_dal::reactor_assignments::ReactorAssignment;
use tracing::{debug, info, warn};

use crate::agent_registry::{
    AgentRegistry, FleetLoad, TaskDemand, agents_loading, select_fleet_agent,
};
use cloacina_service_dal::ServiceDal;

/// The reactor host that the server registers before it makes a runner. The
/// assigner needs the agent registry and the delivery relay, which the server
/// makes later. Until [`LateReactorHost::set`], the server does not load a
/// package with a reactor. It tries the load again later.
#[derive(Default)]
pub struct LateReactorHost {
    assigner: std::sync::OnceLock<Arc<ReactorAssigner>>,
}

/// The assigner of this server, after the server makes it (CLOACINA-T-1320).
/// The inject routes send events through it. `None`: computation graphs run
/// in the server.
pub fn current() -> Option<Arc<ReactorAssigner>> {
    CURRENT.get().cloned()
}

static CURRENT: std::sync::OnceLock<Arc<ReactorAssigner>> = std::sync::OnceLock::new();

/// A reactor as the server knows it: its row, its spec, and the last report
/// of its owner agent (CLOACINA-T-1321). There is no report until an owner
/// sends one.
#[derive(Debug, Clone)]
pub struct ReportedReactor {
    /// The assignment row of the reactor.
    pub row: ReactorAssignment,
    /// The spec of the reactor, read from the row. It is the default when the
    /// row does not parse.
    pub spec: ReactorSpec,
    /// The last report of the owner agent. `None` until an owner sends one.
    pub report: Option<cloacina::reactor::report::RunnerReport>,
    /// When the server stored that report.
    pub reported_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl ReportedReactor {
    /// The tenant, as the API names it.
    pub fn tenant(&self) -> Option<&str> {
        (!self.row.tenant_id.is_empty()).then_some(self.row.tenant_id.as_str())
    }

    /// The health of a reactor whose owner reports that no worker runs it
    /// (CLOACINA-T-1736): `failed`, with the reason. `None` when a worker runs
    /// it, and when the reactor has no owner.
    pub fn failed_health(&self) -> Option<serde_json::Value> {
        self.row.agent_id.as_ref()?;
        let failure = self.report.as_ref()?.failure.as_ref()?;
        Some(failure.health())
    }

    /// What the server says of the health of a reactor with no status in a
    /// report of its owner: `failed`, `unassigned`, or `starting`.
    pub fn placeholder_health(&self) -> serde_json::Value {
        if let Some(failed) = self.failed_health() {
            return failed;
        }
        serde_json::json!({
            "state": if self.row.agent_id.is_some() { "starting" } else { "unassigned" }
        })
    }
}

/// Where an injected event went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventRoute {
    /// To the owner agent of the accumulator's reactor.
    Sent {
        /// The name of the reactor.
        reactor: String,
        /// The id of the owner agent.
        agent_id: String,
    },
    /// The reactor has no owner now: the event waits for one.
    Held {
        /// The name of the reactor.
        reactor: String,
    },
    /// No reactor of the tenant has an accumulator of that name.
    NoSuchAccumulator,
}

impl LateReactorHost {
    /// Sets the assigner. A second call keeps the first value.
    pub fn set(&self, assigner: Arc<ReactorAssigner>) {
        let _ = CURRENT.set(assigner.clone());
        let _ = self.assigner.set(assigner);
    }

    fn get(&self) -> Result<&Arc<ReactorAssigner>, String> {
        self.assigner
            .get()
            .ok_or_else(|| "the server is still starting its graph runner".to_string())
    }
}

#[async_trait]
impl ReactorHost for LateReactorHost {
    async fn assign(&self, tenant: &str, part: HostedReactorPart) -> Result<(), String> {
        self.get()?.assign(tenant, part).await
    }

    async fn remove_package(&self, tenant: &str, package_name: &str) -> Result<(), String> {
        self.get()?.remove_package(tenant, package_name).await
    }
}

/// How many times the assigner tries a change of a spec again after another
/// replica changed the row first.
const SPEC_TRIES: usize = 8;

/// Gives the build of a package that an agent runs.
#[async_trait]
pub trait PackageBuilds: Send + Sync {
    /// The active build of `package` of `tenant` for an agent of
    /// `agent_triple`, and its language (`"rust"` or `"python"`).
    async fn build_for(
        &self,
        tenant: Option<&str>,
        package: &str,
        agent_triple: &str,
    ) -> Result<(ArtifactRef, String), String>;

    /// The plugin interface version of the active build of `package` of
    /// `tenant` (CLOACINA-T-1775). `None`: the build records none, and each
    /// agent can load it.
    async fn interface_of(
        &self,
        tenant: Option<&str>,
        package: &str,
    ) -> Result<Option<u32>, String>;
}

/// The builds in the tenants' own schemas.
pub struct StoredBuilds {
    /// The schema of a package with no tenant.
    dal: DAL,
    tenant_dals: Arc<dyn TenantDals>,
}

impl StoredBuilds {
    /// The active build of `package`, with the database of its tenant.
    async fn active(
        &self,
        tenant: Option<&str>,
        package: &str,
    ) -> Result<(DAL, DispatchPackage), String> {
        let dal = match tenant {
            Some(tenant) => self.tenant_dals.dal_for(tenant).await?,
            None => self.dal.clone(),
        };
        let active = dal
            .workflow_packages()
            .get_active_dispatch(package, None)
            .await
            .map_err(|e| format!("the build of package '{package}': {e}"))?
            .ok_or_else(|| format!("package '{package}' has no active build"))?;
        Ok((dal, active))
    }
}

#[async_trait]
impl PackageBuilds for StoredBuilds {
    async fn interface_of(
        &self,
        tenant: Option<&str>,
        package: &str,
    ) -> Result<Option<u32>, String> {
        let (_, active) = self.active(tenant, package).await?;
        Ok(active.plugin_interface_version)
    }

    async fn build_for(
        &self,
        tenant: Option<&str>,
        package: &str,
        agent_triple: &str,
    ) -> Result<(ArtifactRef, String), String> {
        let (dal, active) = self.active(tenant, package).await?;
        let primary_target = active.primary_build_target();
        let language = active.language.to_ascii_lowercase();
        // The agent's own build of a Rust package, when there is one. After a
        // failed read, the reactor is not placed until the next tick
        // (CLOACINA-T-1793).
        let (digest, target) = if language == "python" {
            (active.content_hash.clone(), primary_target)
        } else {
            match dal
                .workflow_packages()
                .get_artifact_digest_for_target(package, &active.version, agent_triple)
                .await
                .map_err(|e| format!("the build of package '{package}' for {agent_triple}: {e}"))?
            {
                Some(digest) => (digest, agent_triple.to_string()),
                None => (active.content_hash.clone(), primary_target),
            }
        };
        Ok((
            ArtifactRef {
                fetch_url: format!("/v1/agent/artifact/{digest}"),
                digest,
                build_target_triple: target,
            },
            language,
        ))
    }
}

/// The size limits of the server's reactors (CLOACINA-T-1327). They apply to
/// the reactors on agents, and to the reactors of a server with single trust
/// (CLOACINA-T-1380). The server sets them at start from
/// `--reactor-value-max-bytes`, `--reactor-checkpoint-warn-bytes`,
/// `--reactor-checkpoint-max-bytes` and `--reactor-queue-max-bytes`.
static LIMITS: RwLock<ReactorLimits> = RwLock::new(ReactorLimits::DEFAULT);

/// Sets the size limits of the server's reactors. The server calls it once at
/// start, before it makes the assigner and the graph scheduler.
pub fn set_limits(limits: ReactorLimits) {
    *LIMITS.write().unwrap_or_else(|e| e.into_inner()) = limits;
}

/// The size limits that [`set_limits`] set, else the defaults.
pub fn configured_limits() -> ReactorLimits {
    *LIMITS.read().unwrap_or_else(|e| e.into_inner())
}

/// The server's [`ReactorHost`].
pub struct ReactorAssigner {
    /// The global tables: `reactor_assignments` and the delivery outbox.
    dal: DAL,
    builds: Arc<dyn PackageBuilds>,
    agent_registry: Arc<AgentRegistry>,
    delivery_wake: cloacina::delivery::WakeHandle,
    /// The size limits that each start holds (CLOACINA-T-1327).
    limits: ReactorLimits,
}

/// The tenant of a row as the fleet names it: `""` is no tenant.
fn tenant_of(row_tenant: &str) -> Option<String> {
    (!row_tenant.is_empty()).then(|| row_tenant.to_string())
}

impl ReactorAssigner {
    /// Makes the assigner. It reads the package builds from the admin DAL and
    /// the tenant DALs.
    pub fn new(
        dal: DAL,
        tenant_dals: Arc<dyn TenantDals>,
        agent_registry: Arc<AgentRegistry>,
        delivery_wake: cloacina::delivery::WakeHandle,
    ) -> Self {
        let builds = Arc::new(StoredBuilds {
            dal: dal.clone(),
            tenant_dals,
        });
        Self::with_builds(dal, builds, agent_registry, delivery_wake)
    }

    /// Makes the assigner with a given source of package builds.
    pub fn with_builds(
        dal: DAL,
        builds: Arc<dyn PackageBuilds>,
        agent_registry: Arc<AgentRegistry>,
        delivery_wake: cloacina::delivery::WakeHandle,
    ) -> Self {
        Self {
            dal,
            builds,
            agent_registry,
            delivery_wake,
            limits: *LIMITS.read().unwrap_or_else(|e| e.into_inner()),
        }
    }

    /// The size limits of the reactors that this assigner starts.
    pub fn limits(&self) -> ReactorLimits {
        self.limits
    }

    /// Changes the spec of a reactor with `change`, from the spec of the row.
    /// Returns whether the spec changed.
    async fn change_spec(
        &self,
        tenant: &str,
        reactor: &str,
        change: impl Fn(ReactorSpec) -> ReactorSpec,
    ) -> Result<bool, String> {
        let rows = self.dal.reactor_assignments();
        for _ in 0..SPEC_TRIES {
            let row = rows.get(tenant, reactor).await.map_err(|e| e.to_string())?;
            match row {
                None => {
                    let spec = change(ReactorSpec::default()).to_canonical_json()?;
                    if rows
                        .insert_if_absent(tenant, reactor, &spec)
                        .await
                        .map_err(|e| e.to_string())?
                    {
                        return Ok(true);
                    }
                }
                Some(row) => {
                    let new = change(ReactorSpec::from_json(&row.spec)?).to_canonical_json()?;
                    if new == row.spec {
                        return Ok(false);
                    }
                    if rows
                        .update_spec(tenant, reactor, &row.spec, &new)
                        .await
                        .map_err(|e| e.to_string())?
                    {
                        return Ok(true);
                    }
                }
            }
        }
        Err(format!(
            "the spec of reactor '{reactor}' changed {SPEC_TRIES} times while this change waited"
        ))
    }

    /// The reactor that the accumulator `name` feeds, with its row. With a
    /// `tenant`: of that tenant only. With no tenant (a platform admin key with no
    /// tenant): of each tenant, when exactly one has an accumulator of that name.
    /// When more than one has it, the error names them.
    ///
    /// # Errors
    ///
    /// Returns a message when the read of the rows fails, or more than one
    /// tenant has the accumulator.
    pub async fn reactor_of_accumulator(
        &self,
        tenant: Option<&str>,
        accumulator: &str,
    ) -> Result<Option<ReactorAssignment>, String> {
        let rows = self
            .dal
            .reactor_assignments()
            .list()
            .await
            .map_err(|e| e.to_string())?;
        let mut found: Vec<ReactorAssignment> = rows
            .into_iter()
            .filter(|row| {
                tenant.is_none_or(|t| row.tenant_id == t)
                    && ReactorSpec::from_json(&row.spec)
                        .is_ok_and(|s| s.has_accumulator(accumulator))
            })
            .collect();
        if found.len() > 1 {
            let tenants: Vec<&str> = found.iter().map(|r| r.tenant_id.as_str()).collect();
            return Err(format!(
                "accumulator '{accumulator}' is in more than one tenant ({}); use a key of the tenant",
                tenants.join(", ")
            ));
        }
        Ok(found.pop())
    }

    /// Sends an event to the accumulator `name` of a reactor of `tenant`
    /// (CLOACINA-T-1320). The event is an outbox row for the owner agent of the
    /// reactor. When the reactor has no owner, the event waits. The agent acks the
    /// row only after a stored checkpoint covers the event.
    ///
    /// # Errors
    ///
    /// Returns a message when the lookup of the reactor fails, the payload does
    /// not serialize, or the write of the outbox row fails.
    pub async fn route_event(
        &self,
        tenant: Option<&str>,
        accumulator: &str,
        event: &[u8],
    ) -> Result<EventRoute, String> {
        use base64::Engine as _;
        let Some(row) = self.reactor_of_accumulator(tenant, accumulator).await? else {
            return Ok(EventRoute::NoSuchAccumulator);
        };
        let payload = serde_json::to_vec(&ReactorEventPacket {
            accumulator: accumulator.to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(event),
        })
        .map_err(|e| e.to_string())?;
        let recipient = match &row.agent_id {
            Some(agent_id) => format!("{AGENT_RECIPIENT_PREFIX}{agent_id}"),
            None => reactor_hold_recipient(&row.reactor_name),
        };
        self.dal
            .delivery_outbox()
            .enqueue(NewDeliveryOutbox {
                recipient,
                kind: reactor_event_kind(&row.reactor_name),
                tenant_id: tenant_of(&row.tenant_id),
                payload,
            })
            .await
            .map_err(|e| e.to_string())?;
        self.delivery_wake.wake();
        Ok(match row.agent_id {
            Some(agent_id) => EventRoute::Sent {
                reactor: row.reactor_name,
                agent_id,
            },
            None => EventRoute::Held {
                reactor: row.reactor_name,
            },
        })
    }

    /// The reactor `name`, with its row and the last report of its owner. With a
    /// `tenant`: of that tenant only. With no tenant (a platform admin key with no
    /// tenant): of each tenant, when exactly one has a reactor of that name.
    ///
    /// # Errors
    ///
    /// Returns a message when the read of the reactors fails, or more than one
    /// tenant has a reactor of that name.
    pub async fn reactor(
        &self,
        tenant: Option<&str>,
        name: &str,
    ) -> Result<Option<ReportedReactor>, String> {
        let mut found: Vec<ReportedReactor> = self
            .reactors()
            .await?
            .into_iter()
            .filter(|r| r.row.reactor_name == name && tenant.is_none_or(|t| r.row.tenant_id == t))
            .collect();
        if found.len() > 1 {
            return Err(format!(
                "reactor '{name}' is in more than one tenant; use a key of the tenant"
            ));
        }
        Ok(found.pop())
    }

    /// Each reactor, with its row and the last report of its owner.
    ///
    /// # Errors
    ///
    /// Returns a message when the read of the rows fails.
    pub async fn reactors(&self) -> Result<Vec<ReportedReactor>, String> {
        let rows = self
            .dal
            .reactor_assignments()
            .list_with_status()
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(row, stored)| ReportedReactor {
                spec: ReactorSpec::from_json(&row.spec).unwrap_or_default(),
                reported_at: stored.as_ref().map(|s| s.at),
                report: stored.and_then(|s| serde_json::from_str(&s.status).ok()),
                row,
            })
            .collect())
    }

    /// Sends a command (fire, pause, resume) to the owner agent of the reactor
    /// (CLOACINA-T-1321). The command is an outbox row, as an event is. When the
    /// reactor has no owner, the command waits for one.
    ///
    /// # Errors
    ///
    /// Returns a message when the command does not serialize, or the write of
    /// the outbox row fails.
    pub async fn send_command(
        &self,
        row: &ReactorAssignment,
        command: &cloacina_api_types::reactor::ReactorCommand,
    ) -> Result<EventRoute, String> {
        let payload = serde_json::to_vec(command).map_err(|e| e.to_string())?;
        let recipient = match &row.agent_id {
            Some(agent_id) => format!("{AGENT_RECIPIENT_PREFIX}{agent_id}"),
            None => reactor_hold_recipient(&row.reactor_name),
        };
        self.dal
            .delivery_outbox()
            .enqueue(NewDeliveryOutbox {
                recipient,
                kind: reactor_command_kind(&row.reactor_name),
                tenant_id: tenant_of(&row.tenant_id),
                payload,
            })
            .await
            .map_err(|e| e.to_string())?;
        self.delivery_wake.wake();
        Ok(match &row.agent_id {
            Some(agent_id) => EventRoute::Sent {
                reactor: row.reactor_name.clone(),
                agent_id: agent_id.clone(),
            },
            None => EventRoute::Held {
                reactor: row.reactor_name.clone(),
            },
        })
    }

    /// Moves the open events and commands of a reactor from one recipient to
    /// another. Returns false when a write failed: some rows did not move.
    async fn move_events(&self, row: &ReactorAssignment, from: &str, to: &str) -> bool {
        let mut moved_all = true;
        for kind in [
            reactor_event_kind(&row.reactor_name),
            reactor_command_kind(&row.reactor_name),
        ] {
            match self
                .dal
                .delivery_outbox()
                .reassign_open_rows_of_kind(from, to, &kind, tenant_of(&row.tenant_id).as_deref())
                .await
            {
                Ok(0) => {}
                Ok(moved) => {
                    debug!(reactor = %row.reactor_name, moved, from, to, "the reactor's open rows moved");
                    self.delivery_wake.wake();
                }
                Err(e) => {
                    warn!(reactor = %row.reactor_name, error = %e, "could not move the reactor's open rows");
                    moved_all = false;
                }
            }
        }
        moved_all
    }

    /// Holds the open events of each reactor of a dead agent, whose rows have
    /// the recipient `recipient`. Returns false when a read or a write failed.
    async fn hold_events_of(&self, agent_id: &str, recipient: &str) -> bool {
        let rows = match self.dal.reactor_assignments().list().await {
            Ok(rows) => rows,
            Err(e) => {
                warn!(agent_id, error = %e, "could not read the reactors of a dead agent");
                return false;
            }
        };
        let mut held = true;
        for row in rows
            .iter()
            .filter(|r| r.agent_id.as_deref() == Some(agent_id))
        {
            let hold = reactor_hold_recipient(&row.reactor_name);
            held &= self.move_events(row, recipient, &hold).await;
        }
        held
    }

    /// Closes the open starts of a dead agent, and holds the open events of its
    /// reactors. The dead-agent sweep calls it before it moves the other open rows
    /// of the agent to a live agent.
    ///
    /// Returns false when a read or a write failed (CLOACINA-T-1791). Then rows
    /// of a reactor can still have the dead agent as their recipient. The sweep
    /// must not give them to a live agent. When [`Self::tick`] gives the reactor
    /// its next owner, it moves the events and closes the start.
    #[must_use]
    pub async fn close_starts_of(&self, agent_id: &str) -> bool {
        let recipient = format!("{AGENT_RECIPIENT_PREFIX}{agent_id}");
        let mut clean = self.hold_events_of(agent_id, &recipient).await;
        match self
            .dal
            .delivery_outbox()
            .close_open_rows_of_kind(&recipient, REACTOR_PACKET_KIND)
            .await
        {
            Ok(0) => {}
            Ok(closed) => info!(
                agent_id,
                closed, "the reactor starts of a dead agent are closed; its reactors move"
            ),
            Err(e) => {
                warn!(agent_id, error = %e, "could not close the reactor starts of a dead agent");
                clean = false;
            }
        }
        clean
    }

    /// Gives an owner to each reactor that needs one. That is a reactor with a
    /// changed spec, with no owner, or with an owner that is not live. Each
    /// replica runs it at each sweep. Returns how many reactors this call placed.
    pub async fn tick(&self) -> usize {
        let rows = match self.dal.reactor_assignments().list().await {
            Ok(rows) => rows,
            Err(e) => {
                warn!(error = %e, "could not read the reactor assignments");
                return 0;
            }
        };
        if rows.is_empty() {
            return 0;
        }
        let live = match self.agent_registry.live_agents().await {
            Ok(live) => live,
            Err(e) => {
                warn!(error = %e, "could not read the agent roster; no reactor is placed");
                return 0;
            }
        };
        let mut placed = 0;
        for row in rows {
            if self.place(&row, &live).await {
                placed += 1;
            }
        }
        placed
    }

    /// Places one reactor now, from its row.
    async fn place_now(&self, tenant: &str, reactor: &str) {
        let row = match self.dal.reactor_assignments().get(tenant, reactor).await {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(e) => {
                warn!(reactor, error = %e, "could not read the reactor's assignment");
                return;
            }
        };
        match self.agent_registry.live_agents().await {
            Ok(live) => {
                self.place(&row, &live).await;
            }
            Err(e) => warn!(reactor, error = %e, "could not read the agent roster"),
        }
    }

    /// Makes the owner of `row` agree with its spec and the live agents. Returns
    /// whether this call gave the reactor to an agent.
    // Cognitive complexity 77 (limit 25), 21 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn place(&self, row: &ReactorAssignment, live: &[FleetAgent]) -> bool {
        let reactor = row.reactor_name.as_str();
        let spec = match ReactorSpec::from_json(&row.spec) {
            Ok(spec) => spec,
            Err(e) => {
                warn!(reactor, "{e}");
                return false;
            }
        };
        let owner = row
            .agent_id
            .as_deref()
            .and_then(|id| live.iter().find(|a| a.agent_id == id));
        let tenant = tenant_of(&row.tenant_id);
        let rows = self.dal.reactor_assignments();

        if !spec.runnable() {
            // No package declares the reactor: it runs nowhere.
            if (row.agent_id.is_some() || row.needs_placement)
                && rows
                    .place(&row.tenant_id, reactor, row.epoch, &row.spec, None)
                    .await
                    .unwrap_or(false)
            {
                self.end_old_start(row, owner.is_some()).await;
                self.hold_events_of_old_owner(row).await;
                info!(reactor, tenant = %row.tenant_id, "the reactor is stopped: no loaded package declares it");
            }
            return false;
        }
        if owner.is_some() && !row.needs_placement {
            return false;
        }

        // CLOACINA-T-1775: only an agent that loads each package of the reactor.
        let loading = match self
            .agents_loading_all(tenant.as_deref(), &spec, live)
            .await
        {
            Ok(loading) => loading,
            Err(e) => {
                warn!(reactor, tenant = %row.tenant_id, "the reactor is not placed: {e}");
                return false;
            }
        };
        // The agent: the live owner (a changed spec starts again in place),
        // else an agent of the tenant that runs reactors and has room.
        let target = match owner.filter(|o| loading.iter().any(|a| a.agent_id == o.agent_id)) {
            Some(owner) => Some(owner.clone()),
            None => {
                let capable: Vec<FleetAgent> = loading
                    .iter()
                    .filter(|a| a.capabilities.iter().any(|c| c == REACTOR_JOB_CAPABILITY))
                    .cloned()
                    .collect();
                let demand = TaskDemand {
                    pool: cloacina_api_types::DEFAULT_AGENT_POOL,
                    cpu_millis: None,
                    memory_bytes: spec.memory_bytes,
                };
                select_fleet_agent(&capable, &tenant, &None, &demand, &FleetLoad::new()).cloned()
            }
        };
        let Some(target) = target else {
            // A live owner that cannot load the changed spec keeps the reactor
            // as it is until an agent can take it (CLOACINA-T-1775). A dead
            // owner is taken off the row, so the reactor shows as unassigned.
            if row.agent_id.is_some()
                && owner.is_none()
                && rows
                    .place(&row.tenant_id, reactor, row.epoch, &row.spec, None)
                    .await
                    .unwrap_or(false)
            {
                self.end_old_start(row, false).await;
                self.hold_events_of_old_owner(row).await;
                info!(reactor, tenant = %row.tenant_id, "the reactor has no owner: no live agent of its tenant can take it");
            }
            return false;
        };

        let epoch = row.epoch + 1;
        let packet = match self
            .start_packet(&row.tenant_id, reactor, epoch, spec, &target)
            .await
        {
            Ok(packet) => packet,
            Err(e) => {
                warn!(reactor, tenant = %row.tenant_id, "the reactor is not placed: {e}");
                return false;
            }
        };
        let payload = match serde_json::to_vec(&packet) {
            Ok(payload) => payload,
            Err(e) => {
                warn!(reactor, error = %e, "serialize the reactor start");
                return false;
            }
        };
        match rows
            .place(
                &row.tenant_id,
                reactor,
                row.epoch,
                &row.spec,
                Some(&target.agent_id),
            )
            .await
        {
            Ok(true) => {}
            // Another replica placed it, or its spec changed: that replica,
            // or the next tick, goes on from the new row.
            Ok(false) => return false,
            Err(e) => {
                warn!(reactor, error = %e, "could not write the reactor's owner");
                return false;
            }
        }
        self.end_old_start(row, owner.is_some()).await;
        // CLOACINA-T-1320: the reactor's open events follow it: those on
        // hold, and those still addressed to the owner before.
        let new_recipient = format!("{AGENT_RECIPIENT_PREFIX}{}", target.agent_id);
        self.move_events(row, &reactor_hold_recipient(reactor), &new_recipient)
            .await;
        if let Some(old) = row.agent_id.as_deref()
            && old != target.agent_id
        {
            self.move_events(
                row,
                &format!("{AGENT_RECIPIENT_PREFIX}{old}"),
                &new_recipient,
            )
            .await;
        }
        let outbox = self.dal.delivery_outbox();
        match outbox
            .enqueue(NewDeliveryOutbox {
                recipient: format!("{AGENT_RECIPIENT_PREFIX}{}", target.agent_id),
                kind: REACTOR_PACKET_KIND.to_string(),
                tenant_id: tenant,
                payload,
            })
            .await
        {
            Ok(start) => {
                let _ = rows
                    .set_start_push(&row.tenant_id, reactor, epoch, start.id)
                    .await;
                self.delivery_wake.wake();
                info!(
                    reactor,
                    tenant = %row.tenant_id,
                    agent_id = %target.agent_id,
                    epoch,
                    "the reactor is given to an agent"
                );
                true
            }
            Err(e) => {
                // The row names an owner that got no start. Ask for a new
                // placement: the next tick sends one at the next epoch.
                warn!(reactor, error = %e, "could not enqueue the reactor start; it is sent again");
                let _ = rows
                    .update_spec(&row.tenant_id, reactor, &row.spec, &row.spec)
                    .await;
                false
            }
        }
    }

    /// The agents of `live` that load the plugin interface of each package of
    /// `spec` (CLOACINA-T-1775).
    async fn agents_loading_all(
        &self,
        tenant: Option<&str>,
        spec: &ReactorSpec,
        live: &[FleetAgent],
    ) -> Result<Vec<FleetAgent>, String> {
        let mut loading = live.to_vec();
        for part in &spec.parts {
            let interface = self.builds.interface_of(tenant, &part.package_name).await?;
            loading = agents_loading(&loading, interface);
        }
        Ok(loading)
    }

    /// The reactor of `row` has no owner now: its open events wait on hold.
    async fn hold_events_of_old_owner(&self, row: &ReactorAssignment) {
        if let Some(old) = row.agent_id.as_deref() {
            self.move_events(
                row,
                &format!("{AGENT_RECIPIENT_PREFIX}{old}"),
                &reactor_hold_recipient(&row.reactor_name),
            )
            .await;
        }
    }

    /// The reactor left the owner of `row`. This closes the start of that owner.
    /// When the owner is still live, this tells it to stop the reactor.
    async fn end_old_start(&self, row: &ReactorAssignment, owner_lives: bool) {
        let Some(old_agent) = row.agent_id.as_deref() else {
            return;
        };
        if let Some(push_id) = row.start_push_id {
            // Acked already when the agent stopped the reactor itself.
            let _ = self.dal.delivery_outbox().mark_acked(push_id).await;
        }
        if owner_lives {
            let tenant = tenant_of(&row.tenant_id);
            let stop_id = reactor_stop_id(tenant.as_deref(), &row.reactor_name, row.epoch);
            crate::fleet_executor::send_cancel(
                &self.dal,
                &self.delivery_wake,
                &row.reactor_name,
                None,
                old_agent,
                tenant,
                &stop_id,
                "the reactor moved to a new epoch",
            )
            .await;
        }
    }

    /// The start of `spec` for `agent` at `epoch`. Each part has the build of its
    /// package for the platform of the agent.
    async fn start_packet(
        &self,
        row_tenant: &str,
        reactor: &str,
        epoch: i64,
        spec: ReactorSpec,
        agent: &FleetAgent,
    ) -> Result<ReactorStartPacket, String> {
        let tenant = tenant_of(row_tenant);
        let mut packages = Vec::with_capacity(spec.parts.len());
        for part in spec.parts {
            let (artifact, language) = self
                .builds
                .build_for(tenant.as_deref(), &part.package_name, &agent.target_triple)
                .await?;
            packages.push(ReactorPackagePart {
                package_name: part.package_name,
                artifact,
                language: Some(language),
                reactor: part.reactor,
                graph: part.graph,
                accumulator_overrides: part.accumulator_overrides,
                entry_module: part.entry_module,
            });
        }
        Ok(ReactorStartPacket {
            protocol_version: cloacina_fleet_protocol::AGENT_PROTOCOL_VERSION,
            tenant_id: tenant,
            reactor_name: reactor.to_string(),
            epoch,
            packages,
            memory_bytes: spec.memory_bytes,
            // Put in when the start is sent on the agent's socket.
            checkpoint: None,
            limits: self.limits,
        })
    }
}

#[async_trait]
impl ReactorHost for ReactorAssigner {
    async fn assign(&self, tenant: &str, part: HostedReactorPart) -> Result<(), String> {
        let reactor = part.reactor_name.clone();
        let changed = self
            .change_spec(tenant, &reactor, |spec| spec.with_part(part.clone()))
            .await?;
        debug!(reactor = %reactor, tenant, changed, "a package's part of a reactor");
        // Also with no change: the row may still wait for an agent.
        self.place_now(tenant, &reactor).await;
        Ok(())
    }

    async fn remove_package(&self, tenant: &str, package_name: &str) -> Result<(), String> {
        let rows = self
            .dal
            .reactor_assignments()
            .list()
            .await
            .map_err(|e| e.to_string())?;
        for row in rows.into_iter().filter(|r| r.tenant_id == tenant) {
            let has = ReactorSpec::from_json(&row.spec).is_ok_and(|s| s.has_package(package_name));
            if !has {
                continue;
            }
            self.change_spec(tenant, &row.reactor_name, |spec| {
                spec.without_package(package_name)
            })
            .await?;
            self.place_now(tenant, &row.reactor_name).await;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use cloacina::cloacina_workflow_plugin::ReactorPackageMetadata;
    use cloacina::models::delivery_outbox::DeliveryOutbox;
    use cloacina_fleet_protocol::{CANCEL_PACKET_KIND, CancelPacket};
    use cloacina_service_dal::FleetAgentRegistration;
    use std::time::Duration;

    const TENANT: &str = "acme";

    /// The build of each package, with this plugin interface version.
    #[derive(Default)]
    struct OneBuild(std::sync::Mutex<Option<u32>>);

    #[async_trait]
    impl PackageBuilds for OneBuild {
        async fn build_for(
            &self,
            _tenant: Option<&str>,
            package: &str,
            agent_triple: &str,
        ) -> Result<(ArtifactRef, String), String> {
            Ok((
                ArtifactRef {
                    digest: format!("digest-{package}"),
                    fetch_url: format!("/v1/agent/artifact/digest-{package}"),
                    build_target_triple: agent_triple.to_string(),
                },
                "rust".to_string(),
            ))
        }

        async fn interface_of(
            &self,
            _tenant: Option<&str>,
            _package: &str,
        ) -> Result<Option<u32>, String> {
            Ok(*self.0.lock().unwrap())
        }
    }

    struct Fixture {
        builds: Arc<OneBuild>,
        dal: DAL,
        registry: Arc<AgentRegistry>,
        assigner: ReactorAssigner,
    }

    /// A server with no agents. `liveness`: an agent with no heartbeat for this
    /// long is dead.
    async fn fixture(liveness: Duration) -> Fixture {
        let db = cloacina::database::test_database().await;
        let dal = DAL::new(db.clone());
        let registry = Arc::new(AgentRegistry::new(db, liveness));
        let builds = Arc::new(OneBuild::default());
        let assigner = ReactorAssigner::with_builds(
            dal.clone(),
            builds.clone(),
            registry.clone(),
            cloacina::delivery::WakeHandle::new(),
        );
        Fixture {
            builds,
            dal,
            registry,
            assigner,
        }
    }

    async fn register(registry: &AgentRegistry, agent_id: &str, tenant: &str, reactors: bool) {
        register_with(registry, agent_id, tenant, reactors, None).await;
    }

    async fn register_with(
        registry: &AgentRegistry,
        agent_id: &str,
        tenant: &str,
        reactors: bool,
        plugin_interface_version: Option<u32>,
    ) {
        registry
            .register(
                FleetAgentRegistration {
                    agent_id: agent_id.to_string(),
                    target_triple: "x86_64-linux".to_string(),
                    capabilities: if reactors {
                        vec![REACTOR_JOB_CAPABILITY.to_string()]
                    } else {
                        vec![]
                    },
                    max_concurrency: 2,
                    cpu_millis: None,
                    memory_bytes: None,
                    agent_version: None,
                    protocol_version: None,
                    plugin_interface_version,
                },
                Vec::new(),
                &cloacina::security::ownership::Principal {
                    key_id: uuid::Uuid::nil(),
                    tenant_id: Some(tenant.to_string()),
                    is_admin: false,
                },
            )
            .await
            .expect("register")
            .expect("the agent id is free");
        // A registered agent has room once its first heartbeat says so.
        registry
            .record_heartbeat(agent_id, 0, 2)
            .await
            .expect("heartbeat");
    }

    fn part(reactor: &str, package: &str, version: &str, declares: bool) -> HostedReactorPart {
        HostedReactorPart {
            reactor_name: reactor.to_string(),
            package_name: package.to_string(),
            package_version: version.to_string(),
            reactor: declares.then(|| ReactorPackageMetadata {
                name: reactor.to_string(),
                package_name: package.to_string(),
                reaction_mode: "when_any".to_string(),
                accumulators: Vec::new(),
                criteria_accumulators: Vec::new(),
                member: None,
            }),
            graph: None,
            accumulator_overrides: Vec::new(),
            entry_module: None,
        }
    }

    async fn row(f: &Fixture, tenant: &str, reactor: &str) -> ReactorAssignment {
        f.dal
            .reactor_assignments()
            .get(tenant, reactor)
            .await
            .unwrap()
            .expect("the reactor has a row")
    }

    async fn open_rows(f: &Fixture, agent_id: &str) -> Vec<DeliveryOutbox> {
        f.dal
            .delivery_outbox()
            .list_open_for_recipient(&format!("agent:{agent_id}"), 100)
            .await
            .unwrap()
    }

    fn starts(rows: &[DeliveryOutbox]) -> Vec<ReactorStartPacket> {
        rows.iter()
            .filter(|r| r.kind == REACTOR_PACKET_KIND)
            .map(|r| serde_json::from_slice(&r.payload).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_reactor_waits_for_an_agent_of_its_tenant_that_runs_reactors() {
        let f = fixture(Duration::from_secs(60)).await;
        // An agent of another tenant, and one of an older release.
        register(&f.registry, "other-tenant", "globex", true).await;
        register(&f.registry, "old-agent", TENANT, false).await;

        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.0.0", true))
            .await
            .unwrap();
        let unassigned = row(&f, TENANT, "rx").await;
        assert_eq!((unassigned.agent_id, unassigned.epoch), (None, 0));
        assert_eq!(f.assigner.tick().await, 0);

        // An agent that can take it connects: the next tick places it.
        register(&f.registry, "agent-a", TENANT, true).await;
        assert_eq!(f.assigner.tick().await, 1);
        let placed = row(&f, TENANT, "rx").await;
        assert_eq!(placed.agent_id.as_deref(), Some("agent-a"));
        assert_eq!((placed.epoch, placed.needs_placement), (1, false));

        let open = open_rows(&f, "agent-a").await;
        let sent = starts(&open);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].epoch, 1);
        assert_eq!(sent[0].tenant_id.as_deref(), Some(TENANT));
        assert_eq!(sent[0].packages[0].artifact.digest, "digest-pkg");
        assert_eq!(placed.start_push_id, Some(open[0].id));
        assert!(open_rows(&f, "other-tenant").await.is_empty());
        assert!(open_rows(&f, "old-agent").await.is_empty());

        // Nothing to do: no second start.
        assert_eq!(f.assigner.tick().await, 0);
        assert_eq!(starts(&open_rows(&f, "agent-a").await).len(), 1);
    }

    /// CLOACINA-T-1327: the start holds the server's size limits.
    #[tokio::test]
    async fn a_start_carries_the_size_limits() {
        let mut f = fixture(Duration::from_secs(60)).await;
        assert_eq!(f.assigner.limits(), ReactorLimits::default());
        let limits = ReactorLimits {
            value_max_bytes: 1024,
            checkpoint_warn_bytes: 0,
            checkpoint_max_bytes: 4096,
            queue_max_bytes: 8192,
        };
        f.assigner.limits = limits;
        register(&f.registry, "agent-a", TENANT, true).await;
        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.0.0", true))
            .await
            .unwrap();
        let sent = starts(&open_rows(&f, "agent-a").await);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].limits, limits);
    }

    #[tokio::test]
    async fn the_same_part_from_each_replica_gives_one_owner_and_one_start() {
        let f = fixture(Duration::from_secs(60)).await;
        register(&f.registry, "agent-a", TENANT, true).await;
        // Every replica loads the package and hands in the same part, here
        // one after the other: SQLite takes one writer at a time. Two at
        // the same moment are the compare of `place`, tested in the DAL.
        for _ in 0..3 {
            f.assigner
                .assign(TENANT, part("rx", "pkg", "1.0.0", true))
                .await
                .unwrap();
        }
        let placed = row(&f, TENANT, "rx").await;
        assert_eq!(placed.epoch, 1);
        assert_eq!(starts(&open_rows(&f, "agent-a").await).len(), 1);
    }

    /// CLOACINA-T-1775: a reactor goes only to an agent that loads the plugin
    /// interface of its package. With none, it waits with no owner.
    #[tokio::test]
    async fn a_reactor_goes_only_to_an_agent_that_loads_its_package() {
        let f = fixture(Duration::from_secs(60)).await;
        *f.builds.0.lock().unwrap() = Some(9);
        register_with(&f.registry, "agent-new", TENANT, true, Some(10)).await;
        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.0.0", true))
            .await
            .unwrap();
        assert_eq!(f.assigner.tick().await, 0);
        assert_eq!(row(&f, TENANT, "rx").await.agent_id, None);
        assert!(starts(&open_rows(&f, "agent-new").await).is_empty());

        register_with(&f.registry, "agent-old", TENANT, true, Some(9)).await;
        assert_eq!(f.assigner.tick().await, 1);
        assert_eq!(
            row(&f, TENANT, "rx").await.agent_id.as_deref(),
            Some("agent-old")
        );
    }

    /// CLOACINA-T-1775: a new version that the live owner cannot load leaves
    /// the reactor on its owner until an agent that loads it connects.
    #[tokio::test]
    async fn a_reactor_stays_on_its_owner_until_an_agent_loads_the_new_version() {
        let f = fixture(Duration::from_secs(60)).await;
        *f.builds.0.lock().unwrap() = Some(9);
        register_with(&f.registry, "agent-old", TENANT, true, Some(9)).await;
        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.0.0", true))
            .await
            .unwrap();

        *f.builds.0.lock().unwrap() = Some(10);
        f.assigner
            .assign(TENANT, part("rx", "pkg", "2.0.0", true))
            .await
            .unwrap();
        assert_eq!(f.assigner.tick().await, 0);
        let kept = row(&f, TENANT, "rx").await;
        assert_eq!(
            (kept.agent_id.as_deref(), kept.epoch),
            (Some("agent-old"), 1)
        );
        assert!(kept.needs_placement, "the server still looks for an agent");
        assert_eq!(starts(&open_rows(&f, "agent-old").await).len(), 1);

        register_with(&f.registry, "agent-new", TENANT, true, Some(10)).await;
        assert_eq!(f.assigner.tick().await, 1);
        let moved = row(&f, TENANT, "rx").await;
        assert_eq!(
            (moved.agent_id.as_deref(), moved.epoch),
            (Some("agent-new"), 2)
        );
        assert_eq!(starts(&open_rows(&f, "agent-new").await).len(), 1);
    }

    #[tokio::test]
    async fn a_dead_agents_reactor_moves_to_a_live_agent_at_a_new_epoch() {
        let f = fixture(Duration::from_secs(1)).await;
        register(&f.registry, "agent-a", TENANT, true).await;
        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.0.0", true))
            .await
            .unwrap();
        assert_eq!(
            row(&f, TENANT, "rx").await.agent_id.as_deref(),
            Some("agent-a")
        );

        // agent-a stops its heartbeat; agent-b is live.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        register(&f.registry, "agent-b", TENANT, true).await;
        let dead = f.registry.sweep_dead().await.unwrap();
        assert_eq!(dead.len(), 1);
        for agent in &dead {
            assert!(f.assigner.close_starts_of(&agent.agent_id).await);
        }
        // The dead agent's start is closed, so the sweep cannot move it.
        assert!(starts(&open_rows(&f, "agent-a").await).is_empty());

        assert_eq!(f.assigner.tick().await, 1);
        let moved = row(&f, TENANT, "rx").await;
        assert_eq!(moved.agent_id.as_deref(), Some("agent-b"));
        assert_eq!(moved.epoch, 2);
        let sent = starts(&open_rows(&f, "agent-b").await);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].epoch, 2);
    }

    #[tokio::test]
    async fn a_new_version_starts_again_in_place_and_an_unload_stops_the_reactor() {
        let f = fixture(Duration::from_secs(60)).await;
        register(&f.registry, "agent-a", TENANT, true).await;
        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.0.0", true))
            .await
            .unwrap();
        let first = row(&f, TENANT, "rx").await;

        // A new version of the package: the same agent, the next epoch, a
        // stop of the old epoch, and the old start closed.
        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.1.0", true))
            .await
            .unwrap();
        let second = row(&f, TENANT, "rx").await;
        assert_eq!(second.agent_id.as_deref(), Some("agent-a"));
        assert_eq!(second.epoch, 2);
        let open = open_rows(&f, "agent-a").await;
        let sent = starts(&open);
        assert_eq!(sent.len(), 1, "the start of epoch 1 is closed");
        assert_eq!(sent[0].epoch, 2);
        assert!(open.iter().all(|r| Some(r.id) != first.start_push_id));
        let stops: Vec<CancelPacket> = open
            .iter()
            .filter(|r| r.kind == CANCEL_PACKET_KIND)
            .map(|r| serde_json::from_slice(&r.payload).unwrap())
            .collect();
        assert_eq!(stops.len(), 1);
        assert_eq!(stops[0].dispatch_id, reactor_stop_id(Some(TENANT), "rx", 1));

        // The package is unloaded: no package declares the reactor. It has
        // no owner, its epoch does not go back, and the agent gets a stop.
        f.assigner.remove_package(TENANT, "pkg").await.unwrap();
        let stopped = row(&f, TENANT, "rx").await;
        assert_eq!((stopped.agent_id, stopped.epoch), (None, 3));
        let open = open_rows(&f, "agent-a").await;
        assert!(starts(&open).is_empty());
        assert!(open.iter().any(|r| {
            r.kind == CANCEL_PACKET_KIND
                && serde_json::from_slice::<CancelPacket>(&r.payload)
                    .unwrap()
                    .dispatch_id
                    == reactor_stop_id(Some(TENANT), "rx", 2)
        }));
        assert_eq!(f.assigner.tick().await, 0);

        // Loaded again: it runs again, above every epoch it had.
        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.1.0", true))
            .await
            .unwrap();
        assert_eq!(row(&f, TENANT, "rx").await.epoch, 4);
    }

    #[tokio::test]
    async fn a_graph_bound_to_a_reactor_of_another_package_waits_for_that_package() {
        let f = fixture(Duration::from_secs(60)).await;
        register(&f.registry, "agent-a", TENANT, true).await;
        f.assigner
            .assign(TENANT, part("rx", "subscriber", "1.0.0", false))
            .await
            .unwrap();
        assert_eq!(row(&f, TENANT, "rx").await.agent_id, None);
        assert!(open_rows(&f, "agent-a").await.is_empty());

        f.assigner
            .assign(TENANT, part("rx", "publisher", "1.0.0", true))
            .await
            .unwrap();
        let sent = starts(&open_rows(&f, "agent-a").await);
        assert_eq!(sent.len(), 1);
        let names: Vec<&str> = sent[0]
            .packages
            .iter()
            .map(|p| p.package_name.as_str())
            .collect();
        assert_eq!(names, vec!["publisher", "subscriber"]);

        // Two tenants keep one reactor name apart.
        register(&f.registry, "agent-g", "globex", true).await;
        f.assigner
            .assign("globex", part("rx", "publisher", "1.0.0", true))
            .await
            .unwrap();
        assert_eq!(
            row(&f, "globex", "rx").await.agent_id.as_deref(),
            Some("agent-g")
        );
        assert_eq!(
            row(&f, TENANT, "rx").await.agent_id.as_deref(),
            Some("agent-a")
        );
    }

    fn part_with_accumulator(reactor: &str, package: &str, accumulator: &str) -> HostedReactorPart {
        let mut part = part(reactor, package, "1.0.0", true);
        part.reactor.as_mut().unwrap().accumulators = vec![
            cloacina::cloacina_workflow_plugin::types::AccumulatorDeclarationEntry {
                name: accumulator.to_string(),
                accumulator_type: "passthrough".to_string(),
                config: Default::default(),
            },
        ];
        part
    }

    async fn events(f: &Fixture, recipient: &str) -> Vec<ReactorEventPacket> {
        f.dal
            .delivery_outbox()
            .list_open_for_recipient(recipient, 100)
            .await
            .unwrap()
            .iter()
            .filter(|r| {
                r.kind
                    .starts_with(cloacina::fleet::REACTOR_EVENT_KIND_PREFIX)
            })
            .map(|r| serde_json::from_slice(&r.payload).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn an_event_goes_to_the_owner_waits_with_none_and_follows_the_reactor() {
        let f = fixture(Duration::from_secs(1)).await;
        f.assigner
            .assign(TENANT, part_with_accumulator("rx", "pkg", "ticks"))
            .await
            .unwrap();
        // No such accumulator in the tenant; and none in another tenant.
        assert_eq!(
            f.assigner
                .route_event(Some(TENANT), "other", b"{}")
                .await
                .unwrap(),
            EventRoute::NoSuchAccumulator
        );
        assert_eq!(
            f.assigner
                .route_event(Some("globex"), "ticks", b"{}")
                .await
                .unwrap(),
            EventRoute::NoSuchAccumulator
        );

        // No agent yet: the event waits.
        assert_eq!(
            f.assigner
                .route_event(Some(TENANT), "ticks", b"1")
                .await
                .unwrap(),
            EventRoute::Held {
                reactor: "rx".to_string()
            }
        );
        assert_eq!(events(&f, &reactor_hold_recipient("rx")).await.len(), 1);

        // An agent takes the reactor: the waiting event goes to it, then the
        // next one, in order.
        register(&f.registry, "agent-a", TENANT, true).await;
        assert_eq!(f.assigner.tick().await, 1);
        assert_eq!(
            f.assigner.route_event(None, "ticks", b"2").await.unwrap(),
            EventRoute::Sent {
                reactor: "rx".to_string(),
                agent_id: "agent-a".to_string()
            }
        );
        use base64::Engine as _;
        let decode = |e: &ReactorEventPacket| {
            base64::engine::general_purpose::STANDARD
                .decode(&e.data)
                .unwrap()
        };
        let at_a = events(&f, "agent:agent-a").await;
        assert_eq!(
            at_a.iter().map(decode).collect::<Vec<_>>(),
            vec![b"1".to_vec(), b"2".to_vec()]
        );
        assert!(events(&f, &reactor_hold_recipient("rx")).await.is_empty());

        // agent-a dies with both events open. They are put on hold, not
        // moved with its other rows, and go to the new owner.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        register(&f.registry, "agent-b", TENANT, true).await;
        for agent in f.registry.sweep_dead().await.unwrap() {
            assert!(f.assigner.close_starts_of(&agent.agent_id).await);
        }
        assert!(events(&f, "agent:agent-a").await.is_empty());
        assert_eq!(events(&f, &reactor_hold_recipient("rx")).await.len(), 2);
        assert_eq!(f.assigner.tick().await, 1);
        let at_b = events(&f, "agent:agent-b").await;
        assert_eq!(
            at_b.iter().map(decode).collect::<Vec<_>>(),
            vec![b"1".to_vec(), b"2".to_vec()]
        );
    }

    /// Renames the table of the reactor assignments away (`away = true`) or
    /// back. While it is away, each read of it fails.
    async fn assignments_away(f: &Fixture, away: bool) {
        use diesel::RunQueryDsl;
        let sql = if away {
            "ALTER TABLE reactor_assignments RENAME TO reactor_assignments_away"
        } else {
            "ALTER TABLE reactor_assignments_away RENAME TO reactor_assignments"
        };
        let conn = f.dal.database.get_sqlite_connection().await.unwrap();
        conn.interact(move |c| diesel::sql_query(sql).execute(c))
            .await
            .unwrap()
            .unwrap();
    }

    /// CLOACINA-T-1791: the sweep cannot read the reactors of a dead agent. Its
    /// work goes to a live agent. The events of its reactor do not: they go to
    /// the next owner of the reactor, and the old start closes.
    #[tokio::test]
    async fn the_sweep_moves_only_work_when_it_cannot_read_the_reactors() {
        let f = fixture(Duration::from_secs(1)).await;
        register(&f.registry, "agent-a", TENANT, true).await;
        f.assigner
            .assign(TENANT, part_with_accumulator("rx", "pkg", "ticks"))
            .await
            .unwrap();
        f.assigner
            .route_event(Some(TENANT), "ticks", b"1")
            .await
            .unwrap();
        f.dal
            .delivery_outbox()
            .enqueue(NewDeliveryOutbox {
                recipient: "agent:agent-a".to_string(),
                kind: cloacina_fleet_protocol::WORK_PACKET_KIND.to_string(),
                tenant_id: Some(TENANT.to_string()),
                payload: b"x".to_vec(),
            })
            .await
            .unwrap();

        // agent-a dies. The live agent does not run reactors.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        register(&f.registry, "agent-b", TENANT, false).await;
        assignments_away(&f, true).await;
        crate::fleet_sweep::sweep_tick(
            &f.registry,
            &f.dal,
            &cloacina::delivery::WakeHandle::new(),
            &crate::delivery_sink::WsDeliverySink::new(),
            Some(&f.assigner),
        )
        .await;
        assignments_away(&f, false).await;
        let kinds: Vec<String> = open_rows(&f, "agent-b")
            .await
            .into_iter()
            .map(|r| r.kind)
            .collect();
        assert_eq!(kinds, [cloacina_fleet_protocol::WORK_PACKET_KIND]);

        // No agent can own the reactor: its event waits on hold.
        assert_eq!(f.assigner.tick().await, 0);
        assert!(open_rows(&f, "agent-a").await.is_empty());
        assert_eq!(events(&f, &reactor_hold_recipient("rx")).await.len(), 1);

        register(&f.registry, "agent-c", TENANT, true).await;
        assert_eq!(f.assigner.tick().await, 1);
        assert_eq!(events(&f, "agent:agent-c").await.len(), 1);
        // Epoch 2 was the row with no owner.
        assert_eq!(starts(&open_rows(&f, "agent-c").await)[0].epoch, 3);
    }

    /// The commands of `reactor` that wait for `recipient`, in their order.
    async fn commands(f: &Fixture, recipient: &str, reactor: &str) -> Vec<serde_json::Value> {
        f.dal
            .delivery_outbox()
            .list_open_for_recipient(recipient, 100)
            .await
            .unwrap()
            .iter()
            .filter(|r| r.kind == reactor_command_kind(reactor))
            .map(|r| serde_json::from_slice(&r.payload).unwrap())
            .collect()
    }

    /// CLOACINA-T-1321: a pause and a resume go to the owner agent, as a fire
    /// does. When the reactor has no owner, they wait and go to the next owner.
    #[tokio::test]
    async fn a_pause_and_a_resume_go_to_the_owner_agent_and_wait_with_none() {
        use cloacina_api_types::reactor::ReactorCommand;
        let f = fixture(Duration::from_secs(60)).await;
        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.0.0", true))
            .await
            .unwrap();
        // No owner yet: the pause waits.
        assert_eq!(
            f.assigner
                .send_command(&row(&f, TENANT, "rx").await, &ReactorCommand::Pause)
                .await
                .unwrap(),
            EventRoute::Held {
                reactor: "rx".to_string()
            }
        );
        assert!(commands(&f, "agent:agent-a", "rx").await.is_empty());

        // An agent takes the reactor: the pause that waited goes to it, and
        // a resume after it.
        register(&f.registry, "agent-a", TENANT, true).await;
        assert_eq!(f.assigner.tick().await, 1);
        assert_eq!(
            f.assigner
                .send_command(&row(&f, TENANT, "rx").await, &ReactorCommand::Resume)
                .await
                .unwrap(),
            EventRoute::Sent {
                reactor: "rx".to_string(),
                agent_id: "agent-a".to_string()
            }
        );
        assert_eq!(
            commands(&f, "agent:agent-a", "rx").await,
            vec![
                serde_json::json!({"command": "pause"}),
                serde_json::json!({"command": "resume"}),
            ]
        );
        assert!(
            commands(&f, &reactor_hold_recipient("rx"), "rx")
                .await
                .is_empty()
        );
    }

    /// CLOACINA-T-1321: the list of reactors has the time of each report. A
    /// reactor that moved has no report from its earlier owner.
    #[tokio::test]
    async fn a_listed_reactor_has_the_time_of_its_report_and_none_after_a_move() {
        let f = fixture(Duration::from_secs(1)).await;
        f.assigner
            .assign(TENANT, part("rx", "pkg", "1.0.0", true))
            .await
            .unwrap();
        register(&f.registry, "agent-a", TENANT, true).await;
        assert_eq!(f.assigner.tick().await, 1);
        let listed = f.assigner.reactors().await.unwrap();
        assert!(listed[0].report.is_none() && listed[0].reported_at.is_none());

        let report =
            serde_json::to_string(&cloacina::reactor::report::RunnerReport::default()).unwrap();
        assert!(
            f.dal
                .reactor_assignments()
                .store_status(TENANT, "rx", "agent-a", 1, &report)
                .await
                .unwrap()
        );
        let listed = f.assigner.reactors().await.unwrap();
        assert!(listed[0].report.is_some());
        let age = chrono::Utc::now().signed_duration_since(listed[0].reported_at.unwrap());
        assert!(age.num_seconds().abs() < 5, "the report is of now: {age}");

        // agent-a dies and agent-b takes the reactor: the report of agent-a
        // is not shown as the report of agent-b.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        register(&f.registry, "agent-b", TENANT, true).await;
        for agent in f.registry.sweep_dead().await.unwrap() {
            assert!(f.assigner.close_starts_of(&agent.agent_id).await);
        }
        assert_eq!(f.assigner.tick().await, 1);
        let listed = f.assigner.reactors().await.unwrap();
        assert_eq!(listed[0].row.agent_id.as_deref(), Some("agent-b"));
        assert!(listed[0].report.is_none() && listed[0].reported_at.is_none());
    }
}
