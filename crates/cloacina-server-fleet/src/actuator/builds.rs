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

//! The build pass of the fleet loop (CLOACINA-T-1409, COLLIERY-I-0705).
//!
//! A package build runs as a Kubernetes Job (or a Docker container). It
//! builds one row and ends. The fleet loop starts the builds on the replica
//! that holds the fleet lock (CLOACINA-A-0008). Thus the caps have one
//! writer. On each tick, [`BuildPass::run`] does these steps:
//!
//! 1. At its first tick, it deletes the long-running compilers of an older
//!    server, once for each start.
//! 2. It lists the live builds of all tenants in one call.
//! 3. It ends the builds that ended. A row that is still `building` has no
//!    result. After an OOM or the deadline, it gets `failed` with the reason,
//!    for example `OOMKilled (exit 137)`. After another end, for example a pod
//!    lost to a node restart, it goes back to `pending` and builds again, at
//!    most [`MAX_BUILD_RETRIES`] times (CLOACINA-T-1591). Then the pass
//!    deletes the Job.
//! 4. It puts a `building` row that has no build back to `pending`.
//! 5. It plans the starts with [`plan_builds`]. The plan has at most
//!    [`MAX_BUILDS_PER_TENANT`] for each tenant and `max_builds` in total. The
//!    oldest row goes first, and the tenants take turns.
//! 6. For each start, it claims the row (`building`) and starts its build. A
//!    tenant with no live build first gets a new build role password.
//!
//! A tenant with packages to describe or to check (`undescribed`,
//! `interface_due`) gets one maintenance build (`--maintenance`). The caps
//! count it.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tracing::{info, warn};
use uuid::Uuid;

use cloacina::cloacina_workflow_plugin::BuildLimits;

use super::build_waits::BuildWaits;
use super::{ActuatorError, FleetActuator};
use crate::autoscaler::limit::StepLimit;

/// The maximum number of live builds of one tenant (COLLIERY-I-0705, decision
/// 1).
pub const MAX_BUILDS_PER_TENANT: u32 = 4;

/// The maximum number of times that the pass builds a row again after its
/// build ended with no result (CLOACINA-T-1591). A node or k3s restart is
/// rare, so two lost builds of one row in a row are already rare. A third
/// loss points to a cause that stays, for example a database that the build
/// cannot reach. Each try can run up to the deadline of the Job.
pub const MAX_BUILD_RETRIES: u32 = 2;

/// How long the pass keeps the retry count of a row after its last retry. A
/// row that never builds again (a newer version replaced it) does not stay
/// in memory.
const RETRY_MEMORY: Duration = Duration::from_secs(24 * 3600);

/// What one build does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildRun {
    /// Builds one claimed row: `cloacina-compiler --build-id <id>`. The name of
    /// the package selects its target folder on the cache volume. `limits`:
    /// the `[metadata.build]` of the package (CLOACINA-T-1485). It is empty
    /// when the package declares none.
    Package {
        /// The id of the row to build.
        id: Uuid,
        /// The name of the package. It selects the target folder on the cache volume.
        name: String,
        /// The `[metadata.build]` limits of the package.
        limits: BuildLimits,
    },
    /// Describes and checks the packages of the tenant:
    /// `cloacina-compiler --maintenance`. `limits`: the `[metadata.build]` of
    /// each package that the build can rebuild from kept source
    /// (CLOACINA-T-1485). The build gets the largest of each value.
    Maintenance {
        /// The `[metadata.build]` limits of each package that the build can rebuild.
        limits: Vec<BuildLimits>,
    },
}

/// Why a build ended without its result. It is the label of
/// `cloacina_build_jobs_failed_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The container went over its memory limit.
    Oom,
    /// The Job ran past its deadline.
    Deadline,
    /// Another end: a non-zero exit, or a Job that ended with no result. When
    /// the row is still `building`, the pass builds it again
    /// (CLOACINA-T-1591).
    Exit,
    /// A `building` row that had no build. Causes are a build that a person
    /// deleted, a failed start, or a compiler of an older server.
    Gone,
    /// The server refused the build before it started: the package's
    /// `[metadata.build]` is over a cap now (CLOACINA-T-1485).
    Refused,
}

impl FailureKind {
    /// Gives the label of the kind for `cloacina_build_jobs_failed_total`.
    pub fn label(self) -> &'static str {
        match self {
            FailureKind::Oom => "oom",
            FailureKind::Deadline => "deadline",
            FailureKind::Exit => "exit",
            FailureKind::Gone => "gone",
            FailureKind::Refused => "refused",
        }
    }
}

/// The state of a build that the actuator lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildState {
    /// Not ended: the caps count it.
    Running,
    /// Ended with exit 0: the compiler wrote `success`, or had nothing to
    /// do.
    Succeeded,
    /// Ended in a different way. `detail` is the reason, for example
    /// `OOMKilled (exit 137), memory limit 6Gi`. When the compiler writes
    /// `failed`, the build ends here with exit 3 (CLOACINA-T-1503). Its row
    /// is not `building`, so the pass writes nothing on it.
    Failed {
        /// Why the build ended without its result.
        kind: FailureKind,
        /// The reason as text.
        detail: String,
    },
}

/// One build of the actuator: a Job, or a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveBuild {
    /// The tenant of the build.
    pub tenant_id: String,
    /// The name of the Job, or the id of the container.
    pub name: String,
    /// The row that it builds. `None`: a maintenance build.
    pub package_id: Option<Uuid>,
    /// The state of the build.
    pub state: BuildState,
}

impl LiveBuild {
    /// Returns `true` when the state of the build is `Running`.
    pub fn is_running(&self) -> bool {
        self.state == BuildState::Running
    }
}

/// What the pass tells the actuator to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildStart {
    /// The tenant of the build to start.
    pub tenant_id: String,
    /// What the build does.
    pub run: BuildRun,
    /// The tenant has no live build. The actuator sets a new password on the
    /// build role of the tenant before it starts this build. It never does this
    /// while a build of the tenant runs, because the new connections of that
    /// build fail.
    pub new_credential: bool,
}

// ---------------------------------------------------------------------------
// The plan
// ---------------------------------------------------------------------------

/// The build queue of a tenant, with only what the plan needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BuildQueue {
    /// The rows in `pending` that no newer row replaces: what a build can claim.
    pub pending: u64,
    /// The creation time of the oldest of these rows. The tenants take turns in this
    /// order.
    pub oldest_pending_at: Option<DateTime<Utc>>,
    /// The tenant has packages to describe or to check, so it needs a maintenance
    /// build.
    pub maintenance_due: bool,
}

/// The queues of one tick.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildQueues {
    /// Each tenant whose queue the pass read, with its queue.
    pub read: Vec<(String, BuildQueue)>,
    /// The tenants whose queue the pass could not read. What they have to
    /// build is unknown. It is not "nothing" (CLOACINA-T-1791).
    pub unread: Vec<String>,
}

impl BuildQueues {
    /// Each tenant of the tick, also a tenant with no queue.
    fn tenants(&self) -> impl Iterator<Item = &str> {
        let read = self.read.iter().map(|(t, _)| t.as_str());
        read.chain(self.unread.iter().map(String::as_str))
    }
}

/// The two caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildCaps {
    /// The most live builds that one tenant can have.
    pub per_tenant: u32,
    /// The most live builds in the cluster, over all tenants.
    pub cluster: u32,
}

/// The cap that a tenant waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cap {
    /// The tenant cap: `BuildCaps::per_tenant`.
    Tenant,
    /// The cluster cap: `BuildCaps::cluster`.
    Cluster,
}

/// One start of the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedStart {
    /// The tenant of the build to start.
    pub tenant_id: String,
    /// `true` for a maintenance build, `false` for a package build.
    pub maintenance: bool,
}

/// What [`plan_builds`] decides for one tick.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildPlan {
    /// In the order of the starts.
    pub starts: Vec<PlannedStart>,
    /// The tenants with `pending` rows after the starts: how many rows, and the
    /// cap that they wait on.
    pub waiting: Vec<(String, u64, Cap)>,
}

/// The builds of the actuator. `None` when the list fails or gets no answer:
/// the failure goes to the log, and the caller skips the pass.
async fn list_builds(actuator: &dyn FleetActuator, limit: &StepLimit) -> Option<Vec<LiveBuild>> {
    match limit.run("builds: list", actuator.list_builds()).await? {
        Ok(b) => Some(b),
        Err(e) => {
            warn!(error = %e, "builds: list of the builds failed; pass skipped");
            None
        }
    }
}

/// Logs each tenant whose builds wait on a cap.
fn report_waiting(waiting: &[(String, u64, Cap)], caps: &BuildCaps) {
    for (tenant, count, cap) in waiting {
        match cap {
            Cap::Tenant => {
                info!(tenant = %tenant, waiting = count, "build waits: tenant cap {}", caps.per_tenant)
            }
            Cap::Cluster => {
                info!(tenant = %tenant, waiting = count, "build waits: cluster cap {}", caps.cluster)
            }
        }
    }
}

/// Plans the starts of one tick. Pure.
///
/// `running` are the live builds. Tenants with `pending` rows take turns,
/// the tenant with the oldest row first. Each turn starts one build of the
/// tenant, while the tenant has fewer than `caps.per_tenant` live builds and
/// the cluster has fewer than `caps.cluster`. Then each tenant that needs a
/// maintenance build and has none gets one, under the same caps.
pub fn plan_builds(
    queues: &[(String, BuildQueue)],
    running: &[LiveBuild],
    caps: BuildCaps,
) -> BuildPlan {
    let mut live: HashMap<&str, u32> = HashMap::new();
    let mut maintenance_live: HashSet<&str> = HashSet::new();
    for build in running {
        *live.entry(build.tenant_id.as_str()).or_default() += 1;
        if build.package_id.is_none() {
            maintenance_live.insert(build.tenant_id.as_str());
        }
    }
    let mut total = running.len() as u64;
    let cluster = u64::from(caps.cluster);

    let mut order: Vec<(&str, &BuildQueue)> = queues
        .iter()
        .filter(|(_, q)| q.pending > 0)
        .map(|(t, q)| (t.as_str(), q))
        .collect();
    // The oldest row first; a queue with no time last; then by name, so the
    // order is the same on every replica.
    order.sort_by(|a, b| {
        (a.1.oldest_pending_at.is_none(), a.1.oldest_pending_at, a.0).cmp(&(
            b.1.oldest_pending_at.is_none(),
            b.1.oldest_pending_at,
            b.0,
        ))
    });
    let mut left: Vec<u64> = order.iter().map(|(_, q)| q.pending).collect();

    let mut plan = BuildPlan::default();
    loop {
        let mut started = false;
        for (i, (tenant, _)) in order.iter().enumerate() {
            if left[i] == 0 || total >= cluster {
                continue;
            }
            let count = live.entry(tenant).or_default();
            if *count >= caps.per_tenant {
                continue;
            }
            *count += 1;
            total += 1;
            left[i] -= 1;
            started = true;
            plan.starts.push(PlannedStart {
                tenant_id: tenant.to_string(),
                maintenance: false,
            });
        }
        if !started {
            break;
        }
    }

    let mut due: Vec<&str> = queues
        .iter()
        .filter(|(t, q)| q.maintenance_due && !maintenance_live.contains(t.as_str()))
        .map(|(t, _)| t.as_str())
        .collect();
    due.sort_unstable();
    for tenant in due {
        let count = live.entry(tenant).or_default();
        if total >= cluster || *count >= caps.per_tenant {
            continue;
        }
        *count += 1;
        total += 1;
        plan.starts.push(PlannedStart {
            tenant_id: tenant.to_string(),
            maintenance: true,
        });
    }

    for (i, (tenant, _)) in order.iter().enumerate() {
        if left[i] > 0 {
            let cap = if live.get(tenant).copied().unwrap_or(0) >= caps.per_tenant {
                Cap::Tenant
            } else {
                Cap::Cluster
            };
            plan.waiting.push((tenant.to_string(), left[i], cap));
        }
    }
    plan
}

/// The kind and the reason that the pass writes on a `building` row whose
/// build ended and that it does not build again. `retries`: how many times
/// the pass built the row again (CLOACINA-T-1591). Pure.
fn end_reason(state: &BuildState, retries: u32) -> (FailureKind, String) {
    match state {
        BuildState::Failed {
            kind: FailureKind::Exit,
            detail,
        } if retries > 0 => (
            FailureKind::Exit,
            format!("the build Job failed: {detail} (retried {retries} times)"),
        ),
        BuildState::Failed { kind, detail } => (*kind, format!("the build Job failed: {detail}")),
        // The compiler ends with 0 when it wrote `success`: a row that is
        // still `building` did not get a result.
        _ => (
            FailureKind::Exit,
            "the build Job ended with no result".to_string(),
        ),
    }
}

/// Logs and counts a row that went back to `pending` to build again
/// (CLOACINA-T-1591).
fn record_retry(tenant: &str, id: Uuid, attempt: u32, detail: &str) {
    warn!(
        tenant = %tenant,
        package_id = %id,
        reason = %detail,
        attempt,
        max = MAX_BUILD_RETRIES,
        "builds: a build ended with no result; back to pending to build again"
    );
    metrics::counter!("cloacina_build_jobs_failed_total", "reason" => FailureKind::Exit.label())
        .increment(1);
}

// ---------------------------------------------------------------------------
// The rows
// ---------------------------------------------------------------------------

/// The build rows of each tenant, as the pass reads and writes them.
#[async_trait]
pub trait BuildRows: Send + Sync {
    /// Each tenant, `public` included, with its queue. A tenant whose queue
    /// the pass cannot read is in `unread`: none of its rows change this tick.
    ///
    /// # Errors
    ///
    /// Returns the text of the error when the read of the tenant list fails.
    async fn queues(&self) -> Result<BuildQueues, String>;
    /// The ids of the `building` rows of the tenant.
    async fn building(&self, tenant_id: &str) -> Result<Vec<Uuid>, String>;
    /// Claims the oldest `pending` row of the tenant: it goes to `building`.
    /// Returns its id, its package name and its `[metadata.build]`
    /// (CLOACINA-T-1485). `None`: there is no row to claim.
    async fn claim(&self, tenant_id: &str) -> Result<Option<(Uuid, String, BuildLimits)>, String>;
    /// Returns the `[metadata.build]` of each package of the tenant that a
    /// maintenance build can rebuild (CLOACINA-T-1485). After an error, no
    /// maintenance build of the tenant starts this tick.
    async fn maintenance_limits(&self, tenant_id: &str) -> Result<Vec<BuildLimits>, String>;
    /// Writes `failed` with `reason` on a row that is still `building`.
    /// `Ok(false)`: the row is not `building`, and the function writes nothing.
    async fn fail(&self, tenant_id: &str, id: Uuid, reason: &str) -> Result<bool, String>;
    /// Puts a `building` row back to `pending`. `Ok(false)`: the row is not
    /// `building`.
    async fn release(&self, tenant_id: &str, id: Uuid) -> Result<bool, String>;
}

/// [`BuildRows`] on the database: `public` in the admin schema, and each other
/// tenant in its own schema.
pub struct DalBuildRows {
    admin: cloacina::database::Database,
    tenants: Arc<crate::tenant_databases::TenantDatabaseCache>,
    limit: StepLimit,
}

impl DalBuildRows {
    /// Makes the rows from the admin database and the cache of the tenant databases.
    pub fn new(
        admin: cloacina::database::Database,
        tenants: Arc<crate::tenant_databases::TenantDatabaseCache>,
    ) -> Self {
        Self {
            admin,
            tenants,
            limit: StepLimit::default(),
        }
    }

    /// Reads the build queue of one tenant. `None` when the read fails: the
    /// failure goes to the log.
    async fn queue(&self, tenant: &str) -> Option<BuildQueue> {
        use cloacina::registry::workflow_registry as registry;
        let db = match self.database(tenant).await {
            Ok(db) => db,
            Err(e) => {
                warn!(tenant = %tenant, error = %e, "builds: no database for the tenant; skipped");
                return None;
            }
        };
        let read = async {
            let stats = registry::build_queue_stats(&db).await?;
            let oldest = registry::oldest_pending_build_at(&db).await?;
            Ok::<_, cloacina::registry::error::RegistryError>(BuildQueue {
                pending: stats.pending,
                oldest_pending_at: oldest,
                maintenance_due: stats.undescribed > 0 || stats.interface_due > 0,
            })
        };
        match read.await {
            Ok(queue) => Some(queue),
            Err(e) => {
                warn!(tenant = %tenant, error = %e, "builds: build queue read failed; skipped");
                None
            }
        }
    }

    async fn database(&self, tenant_id: &str) -> Result<cloacina::database::Database, String> {
        // `public` is a tenant like the others (CLOACINA-T-1063, decision 4
        // of CLOACINA-A-0019); its rows are in the admin schema.
        if tenant_id == "public" {
            return Ok(self.admin.clone());
        }
        self.tenants
            .resolve(tenant_id, &self.admin)
            .await
            .map_err(|e| e.to_string())
    }
}

#[async_trait]
impl BuildRows for DalBuildRows {
    async fn queues(&self) -> Result<BuildQueues, String> {
        let admin = cloacina::database::DatabaseAdmin::new(self.admin.clone());
        let mut tenants = self
            .limit
            .run("builds: list the tenants", admin.list_tenant_schemas())
            .await
            .ok_or("no answer from the database")?
            .map_err(|e| e.to_string())?;
        tenants.insert(0, "public".to_string());
        self.limit.start_pass(&mut tenants, |t| t);
        let mut out = BuildQueues::default();
        for tenant in tenants {
            // The pass has no time left: the tenant is not read.
            if self.limit.gave_up() {
                out.unread.push(tenant);
                continue;
            }
            let read = self.queue(&tenant);
            match self.limit.run_tenant("builds: queue", &tenant, read).await {
                Some(Some(queue)) => out.read.push((tenant, queue)),
                _ => out.unread.push(tenant),
            }
        }
        Ok(out)
    }

    async fn building(&self, tenant_id: &str) -> Result<Vec<Uuid>, String> {
        let db = self.database(tenant_id).await?;
        cloacina::registry::workflow_registry::building_build_ids(&db)
            .await
            .map_err(|e| e.to_string())
    }

    async fn claim(&self, tenant_id: &str) -> Result<Option<(Uuid, String, BuildLimits)>, String> {
        let db = self.database(tenant_id).await?;
        let Some(claimed) = cloacina::registry::workflow_registry::claim_next_build(&db)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        // CLOACINA-T-1485: the server wrote this JSON at upload. A row whose
        // JSON does not read fails here, so it does not go back to `pending`
        // on each tick.
        let limits = match claimed.build_limits.as_deref().map(serde_json::from_str) {
            None => BuildLimits::default(),
            Some(Ok(limits)) => limits,
            Some(Err(e)) => {
                let reason =
                    format!("the stored [metadata.build] of the package does not read: {e}");
                cloacina::registry::workflow_registry::fail_building_build(
                    &db, claimed.id, &reason,
                )
                .await
                .map_err(|e| e.to_string())?;
                warn!(tenant = %tenant_id, package_id = %claimed.id, reason = %reason, "builds: build failed");
                return Ok(None);
            }
        };
        Ok(Some((claimed.id, claimed.package_name, limits)))
    }

    async fn maintenance_limits(&self, tenant_id: &str) -> Result<Vec<BuildLimits>, String> {
        let db = self.database(tenant_id).await?;
        let stored = cloacina::registry::workflow_registry::maintenance_build_limits(&db)
            .await
            .map_err(|e| e.to_string())?;
        // A row whose JSON does not read fails its own build; here it adds
        // nothing.
        Ok(stored
            .iter()
            .filter_map(|json| serde_json::from_str(json).ok())
            .collect())
    }

    async fn fail(&self, tenant_id: &str, id: Uuid, reason: &str) -> Result<bool, String> {
        let db = self.database(tenant_id).await?;
        cloacina::registry::workflow_registry::fail_building_build(&db, id, reason)
            .await
            .map_err(|e| e.to_string())
    }

    async fn release(&self, tenant_id: &str, id: Uuid) -> Result<bool, String> {
        let db = self.database(tenant_id).await?;
        cloacina::registry::workflow_registry::release_build(&db, id)
            .await
            .map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------------------
// The pass
// ---------------------------------------------------------------------------

/// Describes the metrics of the pass. The server calls it once at start.
pub fn describe_metrics() {
    metrics::describe_gauge!(
        "cloacina_builds_running",
        "Live package builds (Jobs or containers) after the last tick of the \
         fleet loop, maintenance builds included (CLOACINA-T-1409). Set only \
         by the replica that led the tick."
    );
    metrics::describe_gauge!(
        "cloacina_builds_waiting",
        "`pending` rows not started on the last tick because of a cap: 4 \
         builds per tenant, or CLOACINA_TENANT_COMPILER_MAX_BUILDS in all \
         (CLOACINA-T-1409). A tenant whose queue cannot be read keeps its last \
         number for 5 minutes (CLOACINA-T-1791)."
    );
    metrics::describe_counter!(
        "cloacina_build_jobs_started_total",
        "Build Jobs (or containers) started by the fleet loop, maintenance \
         builds included (CLOACINA-T-1409)."
    );
    metrics::describe_counter!(
        "cloacina_build_jobs_failed_total",
        "Builds that ended without their result (CLOACINA-T-1409), by \
         `reason`: `oom` (memory limit), `deadline` (the Job's deadline), \
         `exit` (another end; each retry counts, CLOACINA-T-1591), `gone` \
         (a `building` row with no build, put \
         back to `pending`), `refused` (the package's build limits are over a \
         cap of the server, CLOACINA-T-1485)."
    );
}

/// The build pass. The fleet loop keeps one for the life of the server.
pub struct BuildPass {
    rows: Arc<dyn BuildRows>,
    /// The compilers of an older server no longer exist (CLOACINA-T-1409,
    /// decision 9 of COLLIERY-I-0705). The pass sets it once for all tenants.
    old_compilers_removed: AtomicBool,
    /// For each row that the pass built again: how many times, and when the
    /// last time was (CLOACINA-T-1591). Only the leader of the fleet loop
    /// writes it, so a new leader or a restart starts each count again.
    retries: Mutex<HashMap<Uuid, (u32, Instant)>>,
    /// Why the builds that wait do not run yet (CLOACINA-T-1623).
    waits: Arc<BuildWaits>,
    /// The time limit of each step of the pass (CLOACINA-T-1701).
    limit: StepLimit,
}

impl BuildPass {
    /// Makes a pass on `rows`, with no retry counts.
    pub fn new(rows: Arc<dyn BuildRows>) -> Self {
        Self {
            rows,
            old_compilers_removed: AtomicBool::new(false),
            retries: Mutex::new(HashMap::new()),
            waits: Arc::default(),
            limit: StepLimit::default(),
        }
    }

    /// Writes what the pass knows of the builds that wait to `waits`
    /// (CLOACINA-T-1623). The workflow routes read it there.
    pub fn with_waits(mut self, waits: Arc<BuildWaits>) -> Self {
        self.waits = waits;
        self
    }

    /// How many times the pass built the row again.
    fn retries_of(&self, id: Uuid) -> u32 {
        let retries = self.retries.lock().unwrap_or_else(|e| e.into_inner());
        retries.get(&id).map_or(0, |r| r.0)
    }

    /// Records a retry of the row (`Some(count)`), or removes its count
    /// (`None`).
    fn set_retries(&self, id: Uuid, count: Option<u32>) {
        let mut retries = self.retries.lock().unwrap_or_else(|e| e.into_inner());
        match count {
            Some(n) => retries.insert(id, (n, Instant::now())),
            None => retries.remove(&id),
        };
    }

    /// Puts each `building` row that has no build in `listed` back to
    /// `pending`. A read or a write that fails goes to the log, and the pass
    /// goes on.
    async fn release_rows_with_no_build(
        &self,
        queues: &[(String, BuildQueue)],
        listed: &HashSet<Uuid>,
    ) {
        for (tenant, _) in queues {
            let release = self.release_rows_of(tenant, listed);
            self.limit
                .run_tenant("builds: release rows", tenant, release)
                .await;
        }
    }

    /// [`Self::release_rows_with_no_build`] for one tenant.
    async fn release_rows_of(&self, tenant: &str, listed: &HashSet<Uuid>) {
        let ids = match self.rows.building(tenant).await {
            Ok(ids) => ids,
            Err(e) => {
                warn!(tenant = %tenant, error = %e, "builds: building rows read failed");
                return;
            }
        };
        for id in ids.into_iter().filter(|id| !listed.contains(id)) {
            self.release_row(tenant, id).await;
        }
    }

    /// Puts the `building` row `id` of `tenant`, which has no build, back to
    /// `pending`. A write that fails goes to the log.
    async fn release_row(&self, tenant: &str, id: Uuid) {
        match self.rows.release(tenant, id).await {
            Ok(true) => {
                warn!(tenant = %tenant, package_id = %id, "builds: a building row had no build; back to pending");
                metrics::counter!("cloacina_build_jobs_failed_total", "reason" => FailureKind::Gone.label())
                    .increment(1);
            }
            Ok(false) => {}
            Err(e) => {
                warn!(tenant = %tenant, package_id = %id, error = %e, "builds: release failed")
            }
        }
    }

    /// The queues without the tenants that no build can start for
    /// (CLOACINA-T-1769). Their rows stay `pending`, and they use no part of the
    /// caps. The reason goes to the log.
    async fn startable(
        &self,
        actuator: &dyn FleetActuator,
        queues: Vec<(String, BuildQueue)>,
    ) -> Vec<(String, BuildQueue)> {
        let mut out = Vec::with_capacity(queues.len());
        for (tenant, queue) in queues {
            if queue.pending > 0 || queue.maintenance_due {
                let check = actuator.build_refusal(&tenant);
                let step = "builds: check a tenant";
                match self.limit.run_tenant(step, &tenant, check).await {
                    Some(Ok(None)) => {}
                    Some(Ok(Some(reason))) => {
                        warn!(tenant = %tenant, waiting = queue.pending, reason = %reason, "builds: no build of the tenant starts");
                        continue;
                    }
                    Some(Err(e)) => {
                        warn!(tenant = %tenant, error = %e, "builds: check of a tenant failed; no build starts this tick");
                        continue;
                    }
                    // The log has the timeout already.
                    None => continue,
                }
            }
            out.push((tenant, queue));
        }
        out
    }

    /// The run of a planned build of `tenant`: the maintenance build, or the
    /// next pending package, which the function claims. `None` when no
    /// package is pending, or a read or the claim fails. A maintenance build
    /// with the default limits could get too little memory for its packages.
    async fn next_run(&self, tenant: &str, maintenance: bool) -> Option<BuildRun> {
        if maintenance {
            match self.rows.maintenance_limits(tenant).await {
                Ok(limits) => Some(BuildRun::Maintenance { limits }),
                Err(e) => {
                    warn!(tenant = %tenant, error = %e, "builds: maintenance limits read failed; no maintenance build this tick");
                    None
                }
            }
        } else {
            match self.rows.claim(tenant).await {
                Ok(Some((id, name, limits))) => Some(BuildRun::Package { id, name, limits }),
                Ok(None) => None,
                Err(e) => {
                    warn!(tenant = %tenant, error = %e, "builds: claim failed");
                    None
                }
            }
        }
    }

    /// Takes the next run of a planned start, and starts it. Gives true when
    /// the build started.
    async fn start_next(
        &self,
        actuator: &dyn FleetActuator,
        planned: &PlannedStart,
        running: &mut Vec<LiveBuild>,
    ) -> bool {
        let tenant = &planned.tenant_id;
        let Some(run) = self.next_run(tenant, planned.maintenance).await else {
            return false;
        };
        let start = BuildStart {
            new_credential: !running.iter().any(|b| b.tenant_id == *tenant),
            tenant_id: tenant.clone(),
            run,
        };
        self.start_planned(actuator, &start, running).await
    }

    /// Starts one planned build. A build that starts goes into `running`, and
    /// the function gives true. A build that the actuator refuses fails its
    /// row with the reason (CLOACINA-T-1485). A claimed row of a build that
    /// did not start goes back to `pending` on the next tick.
    async fn start_planned(
        &self,
        actuator: &dyn FleetActuator,
        start: &BuildStart,
        running: &mut Vec<LiveBuild>,
    ) -> bool {
        match actuator.start_build(start).await {
            Ok(()) => {
                info!(tenant = %start.tenant_id, run = ?start.run, "builds: build started");
                metrics::counter!("cloacina_build_jobs_started_total").increment(1);
                if let BuildRun::Package { id, .. } = &start.run {
                    self.waits.forget_failed_starts(*id);
                }
                running.push(LiveBuild {
                    tenant_id: start.tenant_id.clone(),
                    name: String::new(),
                    package_id: match start.run {
                        BuildRun::Package { id, .. } => Some(id),
                        BuildRun::Maintenance { .. } => None,
                    },
                    state: BuildState::Running,
                });
                true
            }
            // CLOACINA-T-1485: the package asks for more than a cap now.
            // Its row fails with the reason; nothing tries it again.
            Err(ActuatorError::BuildRefused(reason)) => {
                if let BuildRun::Package { id, .. } = &start.run {
                    self.waits.forget_failed_starts(*id);
                    self.refuse_build(&start.tenant_id, *id, &reason).await;
                }
                false
            }
            // A claimed row with no build goes back to `pending` on the
            // next tick.
            Err(e) => {
                warn!(tenant = %start.tenant_id, run = ?start.run, error = %e, "builds: start failed");
                if let BuildRun::Package { id, .. } = &start.run {
                    self.waits.record_failed_start(*id);
                }
                false
            }
        }
    }

    /// Forgets the retries of the builds that are long gone, and ends each
    /// listed build that does not run.
    async fn end_listed_builds(&self, actuator: &dyn FleetActuator, builds: &[LiveBuild]) {
        self.retries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, (_, at)| at.elapsed() < RETRY_MEMORY);
        for build in builds.iter().filter(|b| !b.is_running()) {
            let end = self.end_build(actuator, build);
            self.limit
                .run_tenant("builds: end a build", &build.tenant_id, end)
                .await;
        }
    }

    /// One tick. It runs inside the fleet leader lock. Returns how many builds it
    /// started.
    pub async fn run(&self, actuator: &dyn FleetActuator) -> u32 {
        let Some(max_builds) = actuator.max_builds() else {
            return 0;
        };
        let queues = match self.rows.queues().await {
            Ok(q) => q,
            Err(e) => {
                warn!(error = %e, "builds: tenant list read failed; pass skipped");
                return 0;
            }
        };

        if !self.old_compilers_removed.load(Ordering::Relaxed) {
            self.remove_old_compilers(actuator, &queues).await;
        }

        let Some(builds) = list_builds(actuator, &self.limit).await else {
            return 0;
        };
        self.end_listed_builds(actuator, &builds).await;

        // A `building` row with no build of its own goes back to `pending`.
        // An ended build that is still listed keeps its row: the next tick
        // ends it.
        let listed: HashSet<Uuid> = builds.iter().filter_map(|b| b.package_id).collect();
        let BuildQueues { read, unread } = queues;
        self.release_rows_with_no_build(&read, &listed).await;
        let queues = self.startable(actuator, read).await;

        let mut running: Vec<LiveBuild> = builds.into_iter().filter(|b| b.is_running()).collect();
        let caps = BuildCaps {
            per_tenant: MAX_BUILDS_PER_TENANT,
            cluster: max_builds,
        };
        let plan = plan_builds(&queues, &running, caps);
        report_waiting(&plan.waiting, &caps);
        let waiting = self.waits.record_plan(&plan.waiting, &unread, &caps);
        metrics::gauge!("cloacina_builds_waiting").set(waiting as f64);

        let mut started = 0;
        let mut starts = plan.starts;
        self.limit.start_pass(&mut starts, |s| &s.tenant_id);
        // A start with no answer can still make its build. Another start of
        // the tenant could then set a new password while that build runs. The
        // next tick lists the builds first.
        let mut unknown: HashSet<String> = HashSet::new();
        for planned in starts {
            let tenant = planned.tenant_id.as_str();
            if unknown.contains(tenant) {
                continue;
            }
            let start = self.start_next(actuator, &planned, &mut running);
            match self
                .limit
                .run_tenant("builds: start a build", tenant, start)
                .await
            {
                Some(true) => started += 1,
                Some(false) => {}
                None => {
                    unknown.insert(planned.tenant_id);
                }
            }
            if self.limit.gave_up() {
                break;
            }
        }
        metrics::gauge!("cloacina_builds_running").set(running.len() as f64);
        started
    }

    /// Fails the claimed row of a build that the actuator refused before the
    /// build started (CLOACINA-T-1485).
    async fn refuse_build(&self, tenant: &str, id: Uuid, reason: &str) {
        let reason = format!("the build was refused: {reason}");
        match self.rows.fail(tenant, id, &reason).await {
            Ok(true) => {
                warn!(tenant = %tenant, package_id = %id, reason = %reason, "builds: build refused");
                metrics::counter!("cloacina_build_jobs_failed_total", "reason" => FailureKind::Refused.label())
                    .increment(1);
            }
            Ok(false) => {}
            // The row stays `building` with no build: the next tick puts it
            // back to `pending`, and the start refuses its next claim again.
            Err(e) => {
                warn!(tenant = %tenant, package_id = %id, error = %e, "builds: the refusal of a build was not written")
            }
        }
    }

    /// Writes the end of a build on its row, then deletes the build. A build
    /// that ended with no result on its row and not by an OOM or the deadline
    /// builds again, at most [`MAX_BUILD_RETRIES`] times (CLOACINA-T-1591).
    // Cognitive complexity 36 (limit 25), 8 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn end_build(&self, actuator: &dyn FleetActuator, build: &LiveBuild) {
        let tenant = &build.tenant_id;
        if let Some(id) = build.package_id {
            let retries = self.retries_of(id);
            // The compiler writes its result before it ends, also a failure
            // (exit 3). Thus a row that is still `building` has no result:
            // its pod was lost, or the compiler could not reach the database.
            if let BuildState::Failed {
                kind: FailureKind::Exit,
                detail,
            } = &build.state
                && retries < MAX_BUILD_RETRIES
            {
                self.retry_build(actuator, build, id, retries + 1, detail)
                    .await;
                return;
            }
            let (kind, reason) = end_reason(&build.state, retries);
            match self.rows.fail(tenant, id, &reason).await {
                Ok(true) => {
                    warn!(tenant = %tenant, package_id = %id, reason = %reason, "builds: build failed");
                    metrics::counter!("cloacina_build_jobs_failed_total", "reason" => kind.label())
                        .increment(1);
                }
                Ok(false) => {}
                Err(e) => {
                    // The build stays; the next tick tries again.
                    warn!(tenant = %tenant, package_id = %id, error = %e, "builds: the end of a build was not written");
                    return;
                }
            }
            self.set_retries(id, None);
        } else if let BuildState::Failed { detail, .. } = &build.state {
            warn!(tenant = %tenant, reason = %detail, "builds: maintenance build failed");
        }
        if let Err(e) = actuator.delete_build(build).await {
            warn!(tenant = %tenant, build = %build.name, error = %e, "builds: delete failed");
        }
    }

    /// Puts the row of a build that ended with no result back to `pending`,
    /// as retry `attempt` (CLOACINA-T-1591). The next tick claims the row and
    /// starts a new build.
    async fn retry_build(
        &self,
        actuator: &dyn FleetActuator,
        build: &LiveBuild,
        id: Uuid,
        attempt: u32,
        detail: &str,
    ) {
        let tenant = &build.tenant_id;
        // The old build goes first. A new build of the row has the same Job
        // name, and an old build that stays listed would end the new one.
        if let Err(e) = actuator.delete_build(build).await {
            warn!(tenant = %tenant, build = %build.name, error = %e, "builds: delete failed");
            return;
        }
        // Recorded before the release: when the release fails, the next tick
        // puts the row back as a row with no build, and the count stays.
        self.set_retries(id, Some(attempt));
        match self.rows.release(tenant, id).await {
            Ok(true) => record_retry(tenant, id, attempt, detail),
            // The row has its result, for example the compiler's `failed`
            // (exit 3). Nothing to build again.
            Ok(false) => self.set_retries(id, None),
            Err(e) => {
                warn!(tenant = %tenant, package_id = %id, error = %e, "builds: release failed")
            }
        }
    }

    /// Deletes the long-running compiler of each tenant, as an older server ran
    /// it. A compiler that does not exist is not an error.
    ///
    /// The removal needs no queue, so it includes the tenants with no queue
    /// read (CLOACINA-T-1791). An old compiler that stays claims the
    /// rows of its tenant, and the pass gives the same rows to its own builds.
    async fn remove_old_compilers(&self, actuator: &dyn FleetActuator, queues: &BuildQueues) {
        let mut done = true;
        for tenant in queues.tenants() {
            let removal = actuator.remove_old_compilers(tenant);
            match self
                .limit
                .run_tenant("builds: remove the old compiler", tenant, removal)
                .await
            {
                Some(Ok(())) => {}
                Some(Err(e)) => {
                    warn!(tenant = %tenant, error = %e, "builds: removal of the old compiler failed; next tick tries again");
                    done = false;
                }
                None => done = false,
            }
        }
        if done {
            info!(
                tenants = queues.tenants().count(),
                "builds: the long-running compilers of an older server are removed"
            );
            self.old_compilers_removed.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::actuator::build_waits::BuildWait;
    use crate::actuator::{ActuatorError, ReconcileOutcome};

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn queue(pending: u64, oldest: i64) -> BuildQueue {
        BuildQueue {
            pending,
            oldest_pending_at: (pending > 0).then(|| at(oldest)),
            maintenance_due: false,
        }
    }

    fn live(tenant: &str, maintenance: bool) -> LiveBuild {
        LiveBuild {
            tenant_id: tenant.to_string(),
            name: String::new(),
            package_id: (!maintenance).then(Uuid::new_v4),
            state: BuildState::Running,
        }
    }

    const CAPS: BuildCaps = BuildCaps {
        per_tenant: 4,
        cluster: 16,
    };

    fn tenants(plan: &BuildPlan) -> Vec<&str> {
        plan.starts.iter().map(|s| s.tenant_id.as_str()).collect()
    }

    // -- plan_builds ----------------------------------------------------------

    #[test]
    fn a_tenant_gets_at_most_four_builds() {
        let plan = plan_builds(&[("acme".into(), queue(10, 0))], &[], CAPS);
        assert_eq!(tenants(&plan), ["acme"; 4]);
        assert_eq!(plan.waiting, vec![("acme".to_string(), 6, Cap::Tenant)]);

        // Live builds count, maintenance ones too.
        let running = [live("acme", false), live("acme", true), live("acme", false)];
        let plan = plan_builds(&[("acme".into(), queue(10, 0))], &running, CAPS);
        assert_eq!(tenants(&plan), ["acme"]);
        let plan = plan_builds(
            &[("acme".into(), queue(10, 0))],
            &[running.as_slice(), &[live("acme", false)]].concat(),
            CAPS,
        );
        assert!(plan.starts.is_empty());
        assert_eq!(plan.waiting, vec![("acme".to_string(), 10, Cap::Tenant)]);
    }

    #[test]
    fn the_cluster_gets_at_most_max_builds() {
        let queues: Vec<(String, BuildQueue)> =
            (0..6).map(|i| (format!("t{i}"), queue(5, i))).collect();
        let plan = plan_builds(&queues, &[], CAPS);
        assert_eq!(plan.starts.len(), 16);
        let caps = BuildCaps {
            per_tenant: 4,
            cluster: 3,
        };
        let running = [live("x", false)];
        let plan = plan_builds(&queues, &running, caps);
        assert_eq!(tenants(&plan), ["t0", "t1"]);
        assert!(plan.waiting.iter().all(|(_, _, cap)| *cap == Cap::Cluster));
        assert_eq!(plan.waiting.iter().map(|w| w.1).sum::<u64>(), 30 - 2);
        // Full: nothing starts.
        let full: Vec<LiveBuild> = (0..3).map(|_| live("x", false)).collect();
        assert!(plan_builds(&queues, &full, caps).starts.is_empty());
    }

    /// The tenants take turns, the tenant with the oldest row first.
    #[test]
    fn starts_go_round_robin_oldest_row_first() {
        let queues = vec![
            ("beta".to_string(), queue(3, 50)),
            ("acme".to_string(), queue(1, 100)),
            ("gamma".to_string(), queue(2, 10)),
            ("idle".to_string(), queue(0, 0)),
        ];
        let plan = plan_builds(&queues, &[], CAPS);
        assert_eq!(
            tenants(&plan),
            ["gamma", "beta", "acme", "gamma", "beta", "beta"]
        );
        assert!(plan.waiting.is_empty());

        // With room for 4, each tenant gets one before any gets two.
        let caps = BuildCaps {
            per_tenant: 4,
            cluster: 4,
        };
        let plan = plan_builds(&queues, &[], caps);
        assert_eq!(tenants(&plan), ["gamma", "beta", "acme", "gamma"]);
    }

    /// A tenant with packages to describe or check gets one maintenance build,
    /// and the caps count it. It gets no second one while one runs.
    #[test]
    fn a_tenant_with_maintenance_due_gets_one_maintenance_build() {
        let due = BuildQueue {
            maintenance_due: true,
            ..queue(0, 0)
        };
        let plan = plan_builds(&[("acme".into(), due)], &[], CAPS);
        assert_eq!(
            plan.starts,
            vec![PlannedStart {
                tenant_id: "acme".to_string(),
                maintenance: true
            }]
        );
        assert!(
            plan_builds(&[("acme".into(), due)], &[live("acme", true)], CAPS)
                .starts
                .is_empty()
        );

        // Counted: with three builds planned and a cap of 4, the
        // maintenance build is the fourth; with 4 builds there is no room.
        let busy = BuildQueue {
            maintenance_due: true,
            ..queue(3, 0)
        };
        let plan = plan_builds(&[("acme".into(), busy)], &[], CAPS);
        assert_eq!(plan.starts.len(), 4);
        assert!(plan.starts[3].maintenance);
        let busier = BuildQueue {
            maintenance_due: true,
            ..queue(9, 0)
        };
        let plan = plan_builds(&[("acme".into(), busier)], &[], CAPS);
        assert!(plan.starts.iter().all(|s| !s.maintenance));
        let caps = BuildCaps {
            per_tenant: 4,
            cluster: 1,
        };
        assert!(
            plan_builds(&[("acme".into(), due)], &[live("b", false)], caps)
                .starts
                .is_empty()
        );
    }

    // -- the pass -------------------------------------------------------------

    /// Fake rows: for each tenant, the `pending` rows (oldest first) and the
    /// state of each row.
    #[derive(Default)]
    struct FakeRows {
        queues: Mutex<Vec<(String, BuildQueue)>>,
        /// The tenants whose reads fail (CLOACINA-T-1791).
        unreadable: Mutex<HashSet<String>>,
        pending: Mutex<HashMap<String, Vec<(Uuid, String)>>>,
        building: Mutex<HashMap<String, Vec<Uuid>>>,
        failed: Mutex<Vec<(Uuid, String)>>,
        released: Mutex<Vec<Uuid>>,
        claims: Mutex<Vec<Uuid>>,
        maintenance_limits: Mutex<Vec<BuildLimits>>,
        /// `maintenance_limits` fails while this is true.
        limits_unreadable: Mutex<bool>,
    }

    impl FakeRows {
        fn tenant(&self, tenant: &str, pending: usize, maintenance_due: bool) -> Vec<Uuid> {
            let ids: Vec<Uuid> = (0..pending).map(|_| Uuid::new_v4()).collect();
            self.pending.lock().unwrap().insert(
                tenant.to_string(),
                ids.iter().map(|id| (*id, format!("pkg-{id}"))).collect(),
            );
            let mut queues = self.queues.lock().unwrap();
            let oldest = (pending > 0).then(|| at(queues.len() as i64));
            queues.push((
                tenant.to_string(),
                BuildQueue {
                    pending: pending as u64,
                    oldest_pending_at: oldest,
                    maintenance_due,
                },
            ));
            drop(queues);
            ids
        }
        fn set_building(&self, tenant: &str, id: Uuid) {
            self.building
                .lock()
                .unwrap()
                .entry(tenant.to_string())
                .or_default()
                .push(id);
        }
    }

    #[async_trait]
    impl BuildRows for FakeRows {
        async fn queues(&self) -> Result<BuildQueues, String> {
            let unreadable = self.unreadable.lock().unwrap();
            let mut out = BuildQueues::default();
            for (tenant, queue) in self.queues.lock().unwrap().iter().cloned() {
                if unreadable.contains(&tenant) {
                    out.unread.push(tenant);
                } else {
                    out.read.push((tenant, queue));
                }
            }
            Ok(out)
        }
        async fn building(&self, tenant_id: &str) -> Result<Vec<Uuid>, String> {
            Ok(self
                .building
                .lock()
                .unwrap()
                .get(tenant_id)
                .cloned()
                .unwrap_or_default())
        }
        async fn claim(
            &self,
            tenant_id: &str,
        ) -> Result<Option<(Uuid, String, BuildLimits)>, String> {
            let mut pending = self.pending.lock().unwrap();
            let rows = pending.entry(tenant_id.to_string()).or_default();
            if rows.is_empty() {
                return Ok(None);
            }
            let row = rows.remove(0);
            self.claims.lock().unwrap().push(row.0);
            drop(pending);
            self.set_building(tenant_id, row.0);
            Ok(Some((row.0, row.1, BuildLimits::default())))
        }
        async fn fail(&self, tenant_id: &str, id: Uuid, reason: &str) -> Result<bool, String> {
            let mut building = self.building.lock().unwrap();
            let rows = building.entry(tenant_id.to_string()).or_default();
            let Some(i) = rows.iter().position(|r| *r == id) else {
                return Ok(false);
            };
            rows.remove(i);
            self.failed.lock().unwrap().push((id, reason.to_string()));
            Ok(true)
        }
        async fn maintenance_limits(&self, _: &str) -> Result<Vec<BuildLimits>, String> {
            if *self.limits_unreadable.lock().unwrap() {
                return Err("the database is away".to_string());
            }
            Ok(self.maintenance_limits.lock().unwrap().clone())
        }
        async fn release(&self, tenant_id: &str, id: Uuid) -> Result<bool, String> {
            let mut building = self.building.lock().unwrap();
            let rows = building.entry(tenant_id.to_string()).or_default();
            let Some(i) = rows.iter().position(|r| *r == id) else {
                return Ok(false);
            };
            rows.remove(i);
            self.released.lock().unwrap().push(id);
            // `pending` again, and the oldest row: the next claim takes it.
            self.pending
                .lock()
                .unwrap()
                .entry(tenant_id.to_string())
                .or_default()
                .insert(0, (id, format!("pkg-{id}")));
            Ok(true)
        }
    }

    /// Fake actuator: the builds that it holds, and a record of the calls.
    #[derive(Default)]
    struct FakeBuilds {
        builds: Mutex<Vec<LiveBuild>>,
        starts: Mutex<Vec<BuildStart>>,
        deleted: Mutex<Vec<String>>,
        old_removed: Mutex<Vec<String>>,
        /// `start_build` fails while this is true.
        refuse_starts: Mutex<bool>,
        /// `start_build` never answers for this tenant (CLOACINA-T-1701).
        stuck_starts: Mutex<Option<String>>,
        /// `start_build` refuses each package build with this reason while
        /// set, as a package over a cap (CLOACINA-T-1485).
        refuse_packages: Mutex<Option<String>>,
        /// `remove_old_compilers` fails once for this tenant.
        old_fails_once: Mutex<Option<String>>,
        /// No build of this tenant can start (CLOACINA-T-1769).
        blocked: Option<String>,
    }

    impl FakeBuilds {
        fn end(&self, id: Uuid, state: BuildState) {
            for b in self.builds.lock().unwrap().iter_mut() {
                if b.package_id == Some(id) {
                    b.state = state.clone();
                }
            }
        }
        fn running(&self, tenant: &str) -> usize {
            self.builds
                .lock()
                .unwrap()
                .iter()
                .filter(|b| b.tenant_id == tenant && b.is_running())
                .count()
        }
    }

    #[async_trait]
    impl FleetActuator for FakeBuilds {
        async fn reconcile(
            &self,
            _tenant_id: &str,
            desired: u32,
        ) -> Result<ReconcileOutcome, ActuatorError> {
            Ok(ReconcileOutcome {
                running: desired,
                ..Default::default()
            })
        }
        fn max_builds(&self) -> Option<u32> {
            Some(16)
        }
        async fn build_refusal(&self, tenant: &str) -> Result<Option<String>, ActuatorError> {
            let blocked = self.blocked.as_deref() == Some(tenant);
            Ok(blocked.then(|| "a different deployment".to_string()))
        }
        async fn list_builds(&self) -> Result<Vec<LiveBuild>, ActuatorError> {
            Ok(self.builds.lock().unwrap().clone())
        }
        async fn start_build(&self, start: &BuildStart) -> Result<(), ActuatorError> {
            if self.stuck_starts.lock().unwrap().as_ref() == Some(&start.tenant_id) {
                std::future::pending::<()>().await;
            }
            if *self.refuse_starts.lock().unwrap() {
                return Err(ActuatorError::Substrate("quota".to_string()));
            }
            if let (Some(reason), BuildRun::Package { .. }) =
                (self.refuse_packages.lock().unwrap().clone(), &start.run)
            {
                return Err(ActuatorError::BuildRefused(reason));
            }
            self.starts.lock().unwrap().push(start.clone());
            let mut builds = self.builds.lock().unwrap();
            let name = format!("job-{}", builds.len());
            builds.push(LiveBuild {
                tenant_id: start.tenant_id.clone(),
                name,
                package_id: match &start.run {
                    BuildRun::Package { id, .. } => Some(*id),
                    BuildRun::Maintenance { .. } => None,
                },
                state: BuildState::Running,
            });
            Ok(())
        }
        async fn delete_build(&self, build: &LiveBuild) -> Result<(), ActuatorError> {
            self.deleted.lock().unwrap().push(build.name.clone());
            self.builds.lock().unwrap().retain(|b| b.name != build.name);
            Ok(())
        }
        async fn remove_old_compilers(&self, tenant_id: &str) -> Result<(), ActuatorError> {
            let mut once = self.old_fails_once.lock().unwrap();
            if once.as_deref() == Some(tenant_id) {
                *once = None;
                return Err(ActuatorError::Substrate("timeout".to_string()));
            }
            self.old_removed.lock().unwrap().push(tenant_id.to_string());
            Ok(())
        }
        fn kind(&self) -> &'static str {
            "fake"
        }
    }

    fn pass(rows: &Arc<FakeRows>) -> BuildPass {
        BuildPass::new(rows.clone())
    }

    /// CLOACINA-T-1701: a start with no answer ends at the limit. The tenant
    /// gets no more starts in this tick, the other tenants get theirs, and the
    /// next tick puts the row back and tries again.
    #[tokio::test(start_paused = true)]
    async fn a_start_with_no_answer_does_not_stop_the_pass() {
        let rows = Arc::new(FakeRows::default());
        let stuck = rows.tenant("acme", 2, false);
        rows.tenant("beta", 1, false);
        let a = FakeBuilds::default();
        *a.stuck_starts.lock().unwrap() = Some("acme".to_string());
        let p = pass(&rows);

        assert_eq!(p.run(&a).await, 1);
        assert_eq!(a.running("beta"), 1);
        assert_eq!(rows.building.lock().unwrap()["acme"], [stuck[0]]);

        *a.stuck_starts.lock().unwrap() = None;
        p.run(&a).await;
        assert_eq!(*rows.released.lock().unwrap(), [stuck[0]]);
        assert_eq!(a.running("acme"), 2);
    }

    /// CLOACINA-T-1769: a tenant that no build can start for keeps its rows
    /// `pending`, and takes no place of a different tenant.
    #[tokio::test]
    async fn a_blocked_tenant_keeps_its_rows_pending() {
        let rows = Arc::new(FakeRows::default());
        rows.tenant("acme", 40, true);
        rows.tenant("beta", 4, false);
        let a = FakeBuilds {
            blocked: Some("acme".to_string()),
            ..Default::default()
        };
        assert_eq!(pass(&rows).run(&a).await, 4);
        assert_eq!(a.running("beta"), 4);
        assert_eq!(rows.pending.lock().unwrap()["acme"].len(), 40);
        assert!(!rows.building.lock().unwrap().contains_key("acme"));
    }

    /// The pass claims a pending row (`building`) before its build starts, and
    /// the tenant cap holds across ticks. The first build of a tenant gets a new
    /// password, and the next builds do not.
    #[tokio::test]
    async fn a_pending_row_is_claimed_and_gets_a_build_under_the_caps() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 6, false);
        let a = FakeBuilds::default();
        let p = pass(&rows);

        assert_eq!(p.run(&a).await, 4);
        let starts = a.starts.lock().unwrap().clone();
        assert_eq!(starts.len(), 4);
        // Claimed first, oldest first, each started with its own row.
        assert_eq!(*rows.claims.lock().unwrap(), ids[..4]);
        for (s, id) in starts.iter().zip(&ids) {
            assert!(matches!(&s.run, BuildRun::Package { id: i, .. } if i == id));
        }
        assert!(starts[0].new_credential);
        assert!(starts[1..].iter().all(|s| !s.new_credential));
        assert_eq!(rows.building.lock().unwrap()["acme"].len(), 4);

        // The next tick: the cap is full, nothing starts.
        assert_eq!(p.run(&a).await, 0);
        assert_eq!(a.running("acme"), 4);

        // One ends with its result: deleted, the row is not touched, and
        // the next build starts with no new password.
        rows.building
            .lock()
            .unwrap()
            .get_mut("acme")
            .unwrap()
            .retain(|r| *r != ids[0]);
        a.end(ids[0], BuildState::Succeeded);
        assert_eq!(p.run(&a).await, 1);
        assert_eq!(a.deleted.lock().unwrap().len(), 1);
        assert!(rows.failed.lock().unwrap().is_empty());
        assert!(!a.starts.lock().unwrap()[4].new_credential);
        assert_eq!(a.running("acme"), 4);
    }

    /// CLOACINA-T-1623: the pass knows which cap holds the rows of a tenant
    /// back, and forgets it when the rows no longer wait.
    #[tokio::test]
    async fn the_pass_knows_the_cap_that_a_package_waits_on() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 5, false);
        let other = rows.tenant("beta", 1, false);
        let a = FakeBuilds::default();
        let waits = Arc::new(BuildWaits::default());
        let p = pass(&rows).with_waits(waits.clone());

        p.run(&a).await;
        assert_eq!(
            waits.of("acme", ids[4]),
            Some(BuildWait::Cap {
                cap: Cap::Tenant,
                max: MAX_BUILDS_PER_TENANT
            })
        );
        assert_eq!(waits.of("beta", other[0]), None, "its build runs");

        rows.queues.lock().unwrap().clear();
        p.run(&a).await;
        assert_eq!(waits.of("acme", ids[4]), None);
    }

    /// CLOACINA-T-1623: the pass counts the starts that fail, and forgets
    /// them when the build starts.
    #[tokio::test]
    async fn the_pass_knows_a_build_that_does_not_start() {
        let rows = Arc::new(FakeRows::default());
        let id = rows.tenant("acme", 1, false)[0];
        let a = FakeBuilds::default();
        *a.refuse_starts.lock().unwrap() = true;
        let waits = Arc::new(BuildWaits::default());
        let p = pass(&rows).with_waits(waits.clone());

        for tries in 1..=3 {
            p.run(&a).await;
            // The row says `building`, and no build runs.
            assert_eq!(rows.building.lock().unwrap()["acme"], [id]);
            assert_eq!(a.running("acme"), 0);
            assert_eq!(waits.of("acme", id), Some(BuildWait::StartFailed { tries }));
        }

        *a.refuse_starts.lock().unwrap() = false;
        p.run(&a).await;
        assert_eq!(a.running("acme"), 1);
        assert_eq!(waits.of("acme", id), None);
    }

    /// A failed Job writes its reason on the row, and the pass deletes it. A Job
    /// that succeeded but left the row `building` ends the row as `failed`. There
    /// is no retry.
    #[tokio::test]
    async fn an_ended_build_writes_its_reason_and_is_deleted() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 2, false);
        let a = FakeBuilds::default();
        let p = pass(&rows);
        p.run(&a).await;

        a.end(
            ids[0],
            BuildState::Failed {
                kind: FailureKind::Oom,
                detail: "OOMKilled (exit 137), memory limit 6Gi".to_string(),
            },
        );
        a.end(ids[1], BuildState::Succeeded);
        assert_eq!(p.run(&a).await, 0, "no retry");
        let failed = rows.failed.lock().unwrap().clone();
        assert_eq!(
            failed,
            vec![
                (
                    ids[0],
                    "the build Job failed: OOMKilled (exit 137), memory limit 6Gi".to_string()
                ),
                (ids[1], "the build Job ended with no result".to_string()),
            ]
        );
        assert_eq!(a.deleted.lock().unwrap().len(), 2);
        assert!(a.builds.lock().unwrap().is_empty());
        assert!(rows.released.lock().unwrap().is_empty());
    }

    /// CLOACINA-T-1503: the compiler wrote `failed` on the row, then ended
    /// with exit 3. Thus the Job failed. The pass keeps the row's reason and
    /// does not put the row back to `pending`. It does not start the build
    /// again, and it deletes the Job.
    #[tokio::test]
    async fn a_failed_job_after_the_compiler_wrote_failed_changes_nothing_on_the_row() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 1, false);
        let a = FakeBuilds::default();
        let p = pass(&rows);
        p.run(&a).await;
        assert_eq!(a.starts.lock().unwrap().len(), 1);

        // The compiler wrote `failed`: the row is not `building` any more.
        rows.building
            .lock()
            .unwrap()
            .get_mut("acme")
            .unwrap()
            .clear();
        a.end(
            ids[0],
            BuildState::Failed {
                kind: FailureKind::Exit,
                detail: "Error (exit 3)".to_string(),
            },
        );
        assert_eq!(p.run(&a).await, 0, "no retry");
        assert!(rows.failed.lock().unwrap().is_empty());
        assert!(rows.released.lock().unwrap().is_empty());
        assert_eq!(a.deleted.lock().unwrap().len(), 1);
        assert!(a.builds.lock().unwrap().is_empty());
        assert_eq!(a.starts.lock().unwrap().len(), 1);
    }

    /// The end of a build that a node or k3s restart lost: the kubelet
    /// reports the container `Unknown (exit 255)`.
    fn lost() -> BuildState {
        BuildState::Failed {
            kind: FailureKind::Exit,
            detail: "Unknown (exit 255)".to_string(),
        }
    }

    /// The package ids of the package builds that the actuator started.
    fn started_ids(a: &FakeBuilds) -> Vec<Uuid> {
        a.starts
            .lock()
            .unwrap()
            .iter()
            .filter_map(|s| match &s.run {
                BuildRun::Package { id, .. } => Some(*id),
                BuildRun::Maintenance { .. } => None,
            })
            .collect()
    }

    /// CLOACINA-T-1591: a build ended with no result on its row. A restart
    /// lost its pod, or the compiler could not reach the database. The row
    /// goes back to `pending`, and a new build of the row starts. The pass
    /// deletes the old Job first.
    #[tokio::test]
    async fn a_lost_build_goes_back_to_pending_and_builds_again() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 1, false);
        let a = FakeBuilds::default();
        let p = pass(&rows);
        p.run(&a).await;
        assert_eq!(started_ids(&a), ids);

        a.end(ids[0], lost());
        p.run(&a).await;
        assert!(rows.failed.lock().unwrap().is_empty(), "not failed");
        assert_eq!(*rows.released.lock().unwrap(), ids, "back to pending");
        assert_eq!(a.deleted.lock().unwrap().len(), 1, "the old Job is deleted");

        // The next tick claims the row again and starts a new build.
        p.run(&a).await;
        assert_eq!(started_ids(&a), [ids[0], ids[0]]);
        assert_eq!(a.running("acme"), 1);

        // The compiler could not reach the database (exit 1): the same.
        a.end(
            ids[0],
            BuildState::Failed {
                kind: FailureKind::Exit,
                detail: "Error (exit 1)".to_string(),
            },
        );
        p.run(&a).await;
        p.run(&a).await;
        assert!(rows.failed.lock().unwrap().is_empty(), "not failed");
        assert_eq!(started_ids(&a), [ids[0]; 3]);

        // The third build writes its result: the row is not `building`.
        rows.building.lock().unwrap().clear();
        a.end(ids[0], BuildState::Succeeded);
        p.run(&a).await;
        assert!(rows.failed.lock().unwrap().is_empty());
        assert_eq!(started_ids(&a).len(), 3, "no build after the result");
    }

    /// CLOACINA-T-1591: the retries have a limit. After 2 retries, the next
    /// loss ends the row `failed`, and the reason says how many times the
    /// pass built it again.
    #[tokio::test]
    async fn a_build_lost_after_two_retries_fails_with_the_count() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 1, false);
        let a = FakeBuilds::default();
        let p = pass(&rows);
        p.run(&a).await;
        for _ in 0..2 {
            a.end(ids[0], lost());
            p.run(&a).await;
            p.run(&a).await;
        }
        assert_eq!(
            started_ids(&a),
            [ids[0]; 3],
            "the first build and 2 retries"
        );
        assert!(rows.failed.lock().unwrap().is_empty());

        a.end(ids[0], lost());
        p.run(&a).await;
        p.run(&a).await;
        assert_eq!(
            *rows.failed.lock().unwrap(),
            vec![(
                ids[0],
                "the build Job failed: Unknown (exit 255) (retried 2 times)".to_string()
            )]
        );
        assert_eq!(started_ids(&a).len(), 3, "no fourth build");
        assert!(a.builds.lock().unwrap().is_empty(), "the Job is deleted");
    }

    /// CLOACINA-T-1591: an OOM and the deadline still end the row `failed`
    /// at once. They depend on the package, so a new build ends the same way.
    #[tokio::test]
    async fn an_oom_and_the_deadline_are_not_retried() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 2, false);
        let a = FakeBuilds::default();
        let p = pass(&rows);
        p.run(&a).await;
        a.end(
            ids[0],
            BuildState::Failed {
                kind: FailureKind::Oom,
                detail: "OOMKilled (exit 137), memory limit 6Gi".to_string(),
            },
        );
        a.end(
            ids[1],
            BuildState::Failed {
                kind: FailureKind::Deadline,
                detail: "DeadlineExceeded: the Job ran longer than 1020 s".to_string(),
            },
        );
        p.run(&a).await;
        p.run(&a).await;
        let failed: Vec<Uuid> = rows.failed.lock().unwrap().iter().map(|f| f.0).collect();
        assert_eq!(failed, ids);
        assert!(rows.released.lock().unwrap().is_empty(), "no retry");
        assert_eq!(started_ids(&a).len(), 2);
    }

    /// A row whose build did not start goes back to `pending` on the next
    /// tick, and builds again. So does a `building` row whose Job a person
    /// deleted, or that ran in a compiler of an older server.
    #[tokio::test]
    async fn a_building_row_with_no_build_goes_back_to_pending() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 1, false);
        let a = FakeBuilds::default();
        *a.refuse_starts.lock().unwrap() = true;
        let p = pass(&rows);
        assert_eq!(p.run(&a).await, 0);
        assert_eq!(*rows.claims.lock().unwrap(), ids);
        assert_eq!(rows.building.lock().unwrap()["acme"], ids);

        p.run(&a).await;
        assert_eq!(*rows.released.lock().unwrap(), ids);

        // An old build: `building` with no Job.
        let old = Uuid::new_v4();
        rows.set_building("acme", old);
        *a.refuse_starts.lock().unwrap() = false;
        p.run(&a).await;
        assert!(rows.released.lock().unwrap().contains(&old));

        // A listed build that ended keeps its row until it is ended.
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 1, false);
        let a = FakeBuilds::default();
        let p = pass(&rows);
        p.run(&a).await;
        p.run(&a).await;
        assert!(rows.released.lock().unwrap().is_empty());
        assert_eq!(rows.building.lock().unwrap()["acme"], ids);
    }

    /// CLOACINA-T-1485: a package over a cap now (the cap went down after
    /// its upload) fails with the reason, before the actuator makes a build.
    /// The pass does not put it back to `pending`, so nothing tries it again.
    #[tokio::test]
    async fn a_refused_build_fails_its_row_with_the_reason() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 1, false);
        let a = FakeBuilds::default();
        *a.refuse_packages.lock().unwrap() = Some(
            "[metadata.build] memory_limit = '32Gi' is over the server's cap of '16Gi'".into(),
        );
        let p = pass(&rows);
        assert_eq!(p.run(&a).await, 0);
        assert_eq!(
            *rows.failed.lock().unwrap(),
            vec![(
                ids[0],
                "the build was refused: [metadata.build] memory_limit = '32Gi' is over the \
                 server's cap of '16Gi'"
                    .to_string()
            )]
        );
        assert!(a.builds.lock().unwrap().is_empty());
        p.run(&a).await;
        assert!(rows.released.lock().unwrap().is_empty(), "no retry");
        assert_eq!(rows.claims.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_pass_starts_a_maintenance_build_and_ends_it() {
        let rows = Arc::new(FakeRows::default());
        rows.tenant("acme", 0, true);
        let big = BuildLimits {
            memory_limit: Some("12Gi".to_string()),
            ..BuildLimits::default()
        };
        rows.maintenance_limits.lock().unwrap().push(big.clone());
        let a = FakeBuilds::default();
        let p = pass(&rows);
        assert_eq!(p.run(&a).await, 1);
        assert_eq!(
            a.starts.lock().unwrap()[0].run,
            BuildRun::Maintenance { limits: vec![big] },
            "the maintenance build carries the limits of the packages it may rebuild"
        );
        assert!(rows.claims.lock().unwrap().is_empty());
        assert_eq!(p.run(&a).await, 0, "one maintenance build at a time");
        a.builds.lock().unwrap()[0].state = BuildState::Failed {
            kind: FailureKind::Exit,
            detail: "exit 1".to_string(),
        };
        p.run(&a).await;
        assert_eq!(a.deleted.lock().unwrap().len(), 1);
        assert!(rows.failed.lock().unwrap().is_empty());
    }

    /// The upgrade: at its first tick, the pass removes the old compiler of each
    /// tenant, and then not again. The pass tries a failure again on the next
    /// tick.
    #[tokio::test]
    async fn the_old_compilers_are_removed_once_per_start() {
        let rows = Arc::new(FakeRows::default());
        rows.tenant("public", 0, false);
        rows.tenant("acme", 0, false);
        let a = FakeBuilds::default();
        *a.old_fails_once.lock().unwrap() = Some("acme".to_string());
        let p = pass(&rows);
        p.run(&a).await;
        assert_eq!(*a.old_removed.lock().unwrap(), ["public"]);
        p.run(&a).await;
        assert_eq!(*a.old_removed.lock().unwrap(), ["public", "public", "acme"]);
        p.run(&a).await;
        assert_eq!(a.old_removed.lock().unwrap().len(), 3);
        // A new server (a new pass) does it again.
        pass(&rows).run(&a).await;
        assert_eq!(a.old_removed.lock().unwrap().len(), 5);
    }

    /// CLOACINA-T-1791: the pass also removes the old compiler of a tenant whose
    /// queue it cannot read. While one old compiler stays, each tick tries again.
    #[tokio::test]
    async fn the_old_compiler_of_an_unread_tenant_is_removed() {
        let rows = Arc::new(FakeRows::default());
        rows.tenant("public", 0, false);
        rows.tenant("acme", 1, false);
        rows.unreadable.lock().unwrap().insert("acme".to_string());
        let a = FakeBuilds::default();
        *a.old_fails_once.lock().unwrap() = Some("acme".to_string());
        let p = pass(&rows);
        p.run(&a).await;
        assert_eq!(*a.old_removed.lock().unwrap(), ["public"]);
        p.run(&a).await;
        assert_eq!(*a.old_removed.lock().unwrap(), ["public", "public", "acme"]);
        // The pass starts no build for a queue that it did not read.
        assert_eq!(a.running("acme"), 0);
        p.run(&a).await;
        assert_eq!(a.old_removed.lock().unwrap().len(), 3);
    }

    /// CLOACINA-T-1791: a tenant that waits on a cap still waits when the pass
    /// cannot read its queue. A different tenant gets its builds.
    #[tokio::test]
    async fn an_unread_tenant_keeps_what_it_waits_on() {
        let rows = Arc::new(FakeRows::default());
        let ids = rows.tenant("acme", 5, false);
        let a = FakeBuilds::default();
        let waits = Arc::new(BuildWaits::default());
        let p = pass(&rows).with_waits(waits.clone());
        p.run(&a).await;
        let wait = waits.of("acme", ids[4]);
        assert!(wait.is_some());

        rows.unreadable.lock().unwrap().insert("acme".to_string());
        rows.tenant("beta", 1, false);
        assert_eq!(p.run(&a).await, 1);
        assert_eq!(a.running("beta"), 1);
        assert_eq!(waits.of("acme", ids[4]), wait);

        // It reads again, and nothing waits.
        rows.unreadable.lock().unwrap().clear();
        rows.queues.lock().unwrap().clear();
        p.run(&a).await;
        assert_eq!(waits.of("acme", ids[4]), None);
    }

    /// CLOACINA-T-1791: with no limits read, no maintenance build starts. The
    /// next tick starts it with the limits of the packages.
    #[tokio::test]
    async fn a_maintenance_build_waits_for_its_limits() {
        let rows = Arc::new(FakeRows::default());
        rows.tenant("acme", 0, true);
        *rows.limits_unreadable.lock().unwrap() = true;
        let a = FakeBuilds::default();
        let p = pass(&rows);
        assert_eq!(p.run(&a).await, 0);
        *rows.limits_unreadable.lock().unwrap() = false;
        assert_eq!(p.run(&a).await, 1);
    }

    #[tokio::test]
    async fn an_actuator_without_builds_reads_no_queue() {
        struct Unreadable;
        #[async_trait]
        impl BuildRows for Unreadable {
            async fn queues(&self) -> Result<BuildQueues, String> {
                panic!("no queue read for an actuator without builds")
            }
            async fn building(&self, _: &str) -> Result<Vec<Uuid>, String> {
                unreachable!()
            }
            async fn claim(&self, _: &str) -> Result<Option<(Uuid, String, BuildLimits)>, String> {
                unreachable!()
            }
            async fn maintenance_limits(&self, _: &str) -> Result<Vec<BuildLimits>, String> {
                unreachable!()
            }
            async fn fail(&self, _: &str, _: Uuid, _: &str) -> Result<bool, String> {
                unreachable!()
            }
            async fn release(&self, _: &str, _: Uuid) -> Result<bool, String> {
                unreachable!()
            }
        }
        let p = BuildPass::new(Arc::new(Unreadable));
        assert_eq!(p.run(&crate::actuator::NoopActuator).await, 0);
    }
}
