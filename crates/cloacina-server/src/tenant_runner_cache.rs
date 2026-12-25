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

/*
 *  Copyright 2025-2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 */

//! The live `DefaultRunner` of each tenant. CLOACINA-T-0580, CLOACINA-T-1031.
//!
//! Each entry is a complete runner with its own scheduler loop, executor pool
//! and heartbeat. It uses the tenant's `Database` from `TenantDatabaseCache`.
//! Thus the writes of a workflow execution go into the correct tenant schema.
//!
//! The runner of a tenant is the engine of that tenant. Its reconciler loads
//! the tenant's packages and registers their schedules. Its schedulers fire
//! them and move its executions on. Without a runner, no part of the tenant
//! runs. Thus each tenant has a runner from server start until a user deletes
//! the tenant (CLOACINA-T-1031):
//!
//! - [`spawn`] starts a loop. The loop lists the tenant schemas at start and
//!   then each [`RUNNER_PASS_INTERVAL`]. It makes a runner for each tenant
//!   that has none. That covers a restart and a tenant made through another
//!   replica. The loop also stops two kinds of runner, and makes a new one:
//!   - the runner of a schema that does not exist now;
//!   - the runner of a schema that a user dropped and made again with the same
//!     name. Its oid is not the oid of the runner's schema (CLOACINA-T-1129).
//! - The tenant create route and the package upload route call
//!   [`ensure_runner`]. Thus a new tenant and a first publish do not wait for
//!   the loop.
//! - The cache never stops a runner to make room. A stop of the runner stops
//!   the tenant's schedules and its running work. The size of the cache is a
//!   warning limit only.
//!
//! The cache makes a runner on the `Database` that `TenantDatabaseCache`
//! gives the tenant's routes. That pool belongs to the database cache. A stop
//! of the runner leaves the pool open (CLOACINA-T-1152). Thus a route keeps a
//! pool that works. A new runner for the tenant keeps it too, while the old
//! one stops. The pool closes when the database cache drops it and its last
//! clone goes.
//!
//! All per-tenant runners share the `Runtime` inventory through `Arc`:
//! `TaskRegistry`, `WorkflowRegistry`, `TriggerRegistry`, `ReactorRegistry`
//! and `GraphRegistry`. The inventory fills them at process start
//! (post-T-0506), and they have no per-tenant state.
//!
//! A runner leaves the cache when a user deletes its tenant, when its schema
//! does not exist now, and at server shutdown. The cache awaits its
//! `shutdown_services()`, so background tasks join cleanly.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::Arc;

use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use cloacina::Database;
use cloacina::Runtime;
use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::{DefaultRunner, DefaultRunnerConfig};

/// The outcome of an eviction with a limited drain. CLOACINA-T-0581.
#[derive(Debug, Clone)]
pub enum EvictOutcome {
    /// The cache has no runner for this tenant.
    Missing,
    /// The runner drained cleanly within the timeout.
    Drained,
    /// The runner shutdown returned an error. The cache removed the runner.
    ShutdownError(String),
    /// The drain went past the timeout. The cache removed the runner, and the
    /// shutdown goes on in the background, with no await.
    Timeout,
}

impl EvictOutcome {
    /// `true` if a runner existed for this tenant (drained, errored or timed
    /// out). `false` only for `Missing`.
    pub fn was_present(&self) -> bool {
        !matches!(self, EvictOutcome::Missing)
    }
}

/// A hook that the cache calls on each new per-tenant runner. It registers the
/// fleet executor on the dispatcher of the runner (COLLIERY-I-0113 / CLOACINA-T-0634).
/// Each per-tenant runner has its own dispatcher on the tenant's schema.
///
/// Thus each runner needs its own fleet executor, as it needs its routing
/// config. The global `state.runner` is not enough: it uses the admin schema
/// and never runs tenant tasks. The closure builds a `FleetExecutor` for the
/// tenant, with a DAL and a result handler of the tenant. All tenants share
/// the roster, coordinator, wake and runtime. The closure registers the
/// executor under the "fleet" key.
///
/// The closure gives the takeover loop of the executor. The cache stops the
/// loop when it removes the runner (CLOACINA-T-1525).
pub type FleetRegistrar = Arc<dyn Fn(&DefaultRunner) -> tokio::task::JoinHandle<()> + Send + Sync>;

/// How often the server looks for tenants with no runner (CLOACINA-T-1031).
/// A tenant made through another replica gets its runner on this replica
/// within this time.
pub const RUNNER_PASS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// A runner, and the oid of the schema that the cache made it for
/// (CLOACINA-T-1129). A tenant that a user deletes and makes again keeps its
/// name and gets a new oid.
struct Entry {
    runner: Arc<DefaultRunner>,
    /// `None` when the cache cannot read the oid when it builds the runner. The
    /// next pass records the current oid.
    schema_oid: Option<i64>,
    /// The takeover loop of the tenant's fleet executor, when the cache has a
    /// fleet registrar (CLOACINA-T-1525).
    fleet_loop: Option<tokio::task::JoinHandle<()>>,
}

impl Entry {
    /// Stops the fleet loop of the entry, and gives its runner. Each removal
    /// of a runner from the cache goes through here (CLOACINA-T-1525).
    fn stop(self) -> Arc<DefaultRunner> {
        if let Some(fleet_loop) = self.fleet_loop {
            fleet_loop.abort();
        }
        self.runner
    }
}

/// The oid of each schema of `names` that exists, read through `database`.
pub async fn schema_oids(
    database: &Database,
    names: Vec<String>,
) -> Result<HashMap<String, i64>, String> {
    use diesel::RunQueryDsl;

    #[derive(diesel::QueryableByName)]
    struct Row {
        #[diesel(sql_type = diesel::sql_types::Text)]
        nspname: String,
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        oid: i64,
    }

    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let conn = database
        .get_postgres_connection()
        .await
        .map_err(|e| format!("connection: {e}"))?;
    let rows = conn
        .interact(move |conn| {
            diesel::sql_query(
                "SELECT nspname::text AS nspname, oid::bigint AS oid \
                 FROM pg_catalog.pg_namespace WHERE nspname = ANY($1)",
            )
            .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(names)
            .load::<Row>(conn)
        })
        .await
        .map_err(|e| format!("interact: {e}"))?
        .map_err(|e| format!("query: {e}"))?;
    Ok(rows.into_iter().map(|r| (r.nspname, r.oid)).collect())
}

/// The live per-tenant `DefaultRunner` instances, one for each tenant.
pub struct TenantRunnerCache {
    cache: Mutex<HashMap<String, Entry>>,
    /// The cache holds this lock while it builds a runner. Thus two callers
    /// cannot build two runners for one tenant. Else the second runner runs the
    /// tenant's schedules a second time, and nothing can stop it.
    build_lock: Mutex<()>,
    /// The server warns when it holds more runners than this
    /// (`--tenant-runner-cache-size`). It stops none of them.
    warn_above: NonZeroUsize,
    /// The shared `Runtime` for each per-tenant runner. The inventory fills it
    /// once at process start, and nothing changes it after.
    shared_runtime: Arc<Runtime>,
    /// The base runner config. The cache clones it for each new tenant runner.
    base_config: DefaultRunnerConfig,
    /// CLOACINA-T-0634: the fleet executor registrar, if any. The cache calls it on
    /// each per-tenant runner that it makes. Thus fleet routing fires for tenant
    /// workflows.
    fleet_registrar: Option<FleetRegistrar>,
    /// CLOACINA-T-0581 follow-up: the shared `ComputationGraphScheduler`, if any.
    /// The cache installs it on each per-tenant runner with `set_graph_scheduler`.
    /// Thus the tenant's reconciler can send packaged computation graphs to it.
    /// The scheduler stores `tenant_id` per graph (CLOACINA-T-0579). Thus the filter by
    /// tenant in the health endpoints still works with a shared scheduler.
    graph_scheduler: Option<Arc<ComputationGraphScheduler>>,
    /// CLOACINA-T-1123: where the cache reads the limit of the principal that
    /// published a package or created a schedule. `None`: the default of the
    /// recorded role.
    priority_lookup: Option<crate::priority_authority::PrincipalLookup>,
}

impl TenantRunnerCache {
    /// Builds a new cache. `warn_above` is the number of runners above which the
    /// server logs a warning. The cache stops no runner to stay below it. This
    /// call makes the shared runtime from the inventory. Callers must not make it
    /// separately.
    pub fn new(warn_above: NonZeroUsize, base_config: DefaultRunnerConfig) -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            build_lock: Mutex::new(()),
            warn_above,
            shared_runtime: Arc::new(Runtime::new()),
            base_config,
            graph_scheduler: None,
            fleet_registrar: None,
            priority_lookup: None,
        }
    }

    /// CLOACINA-T-1123: reads the limit of the principal that published a
    /// package or created a schedule from the keys, login sessions and accounts
    /// of `lookup`.
    pub fn with_priority_lookup(
        mut self,
        lookup: crate::priority_authority::PrincipalLookup,
    ) -> Self {
        self.priority_lookup = Some(lookup);
        self
    }

    /// CLOACINA-T-0634: installs a fleet executor registrar. Each per-tenant runner
    /// that the cache makes after this call has the fleet executor on its
    /// dispatcher. A dispatcher exists only when `base_config` has a routing
    /// config. Without this call, tasks routed to "fleet" silently use the
    /// per-tenant thread executor.
    pub fn with_fleet_registrar(mut self, registrar: FleetRegistrar) -> Self {
        self.fleet_registrar = Some(registrar);
        self
    }

    /// CLOACINA-T-0581 follow-up: installs a shared graph scheduler. Each
    /// per-tenant runner that the cache makes after this call gets the scheduler
    /// through `DefaultRunner::set_graph_scheduler`. Thus the reconciler can send
    /// computation graph packages to it. Idempotent: a second call replaces the
    /// scheduler reference. Runners that exist already keep the scheduler that
    /// they got when the cache made them.
    pub fn with_graph_scheduler(mut self, scheduler: Arc<ComputationGraphScheduler>) -> Self {
        self.graph_scheduler = Some(scheduler);
        self
    }

    /// Gives the shared `Runtime`, so that callers can install graph schedulers,
    /// register triggers, and similar.
    pub fn shared_runtime(&self) -> Arc<Runtime> {
        self.shared_runtime.clone()
    }

    /// Finds or makes the runner for `tenant_id`, on `tenant_database`. The caller
    /// gets the `Database` from `TenantDatabaseCache` (or equivalent) before the
    /// call. This cache owns only the lifecycle of the runner.
    ///
    /// When the cache has no runner, it makes a new `DefaultRunner` with
    /// `DefaultRunner::with_database` and the cache's `Runtime`. The cache builds
    /// one runner at a time. It stops no runner to make room (CLOACINA-T-1031).
    /// Above the warning limit, the server logs a warning.
    // Cognitive complexity 34 (limit 25), 12 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub async fn get_or_create(
        &self,
        tenant_id: &str,
        tenant_database: Database,
    ) -> Result<Arc<DefaultRunner>, cloacina::WorkflowExecutionError> {
        // Fast path: cached?
        if let Some(entry) = self.cache.lock().await.get(tenant_id) {
            return Ok(entry.runner.clone());
        }

        // Slow path: build a new runner with the shared Runtime. One build at
        // a time; a caller that waited here finds the runner the other made.
        let _build = self.build_lock.lock().await;
        if let Some(entry) = self.cache.lock().await.get(tenant_id) {
            return Ok(entry.runner.clone());
        }
        info!(
            tenant_id = %tenant_id,
            "constructing per-tenant DefaultRunner (CLOACI-T-0580)"
        );
        // CLOACINA-T-1129: the oid of the schema, read before the build. A
        // schema made again after this read gives the runner an old oid, and
        // the next pass replaces it.
        let schema_oid = match schema_oids(&tenant_database, vec![tenant_id.to_string()]).await {
            Ok(oids) => oids.get(tenant_id).copied(),
            Err(e) => {
                warn!(tenant_id = %tenant_id, error = %e, "schema oid not read; the next pass records it");
                None
            }
        };
        // CLOACINA-T-0781: stamp the tenant on this runner's config so its
        // reconciler namespaces tasks `tenant::pkg::wf::task` — that's what the
        // fleet executor routes on, so the tenant's tasks reach its agents.
        let mut config = self.base_config.clone();
        config.set_tenant_id(tenant_id);
        // CLOACINA-T-0890: thread the tenant-scoped secret resolver onto this
        // runner's in-process executor so locally-executed tasks can resolve
        // `{"$secret": …}` bindings. None (KEK unset) fails closed at the task.
        let secret_resolver = crate::secrets::runner_secret_resolver(tenant_id, &tenant_database);
        let runner = DefaultRunner::with_database_secrets(
            tenant_database,
            config,
            Some(self.shared_runtime.clone()),
            secret_resolver,
        )
        .await?;
        // CLOACINA-T-0581 follow-up: install the shared graph scheduler if
        // present so the tenant's reconciler can route packaged CGs.
        if let Some(scheduler) = &self.graph_scheduler {
            runner.set_graph_scheduler(scheduler.clone()).await;
        }
        // CLOACINA-T-0634: register the fleet executor on this runner's dispatcher
        // so tasks routed to "fleet" reach the agent fleet. Must run before the
        // runner starts claiming work; the global runner's registration does not
        // cover tenant schemas.
        let fleet_loop = self
            .fleet_registrar
            .as_ref()
            .map(|registrar| registrar(&runner));
        // CLOACINA-T-1045, CLOACINA-T-1123: a priority that a package of this
        // tenant declares, or a schedule asks for, is held to the limit of
        // who published or created it, at each run start.
        let authority = match &self.priority_lookup {
            Some(lookup) => {
                crate::priority_authority::PublisherLimit::with_lookup(tenant_id, lookup.clone())
            }
            None => crate::priority_authority::PublisherLimit::for_tenant(tenant_id),
        };
        runner.set_priority_authority(Arc::new(authority));
        let runner = Arc::new(runner);

        let held = {
            let mut cache = self.cache.lock().await;
            cache.insert(
                tenant_id.to_string(),
                Entry {
                    runner: runner.clone(),
                    schema_oid,
                    fleet_loop,
                },
            );
            cache.len()
        };
        if held > self.warn_above.get() {
            warn!(
                tenant_runners = held,
                limit = self.warn_above.get(),
                "more tenant runners than --tenant-runner-cache-size; none is stopped. \
                 Each tenant uses up to 2 database connections on each replica: check \
                 Postgres max_connections, then raise the limit"
            );
        }

        Ok(runner)
    }

    /// Evicts the runner of a tenant from the cache, and awaits its graceful
    /// shutdown. The teardown of a tenant delete uses it (CLOACINA-T-0581). Returns
    /// `Ok(true)` when the cache evicted a runner, and `Ok(false)` when it had
    /// none.
    pub async fn evict(&self, tenant_id: &str) -> Result<bool, cloacina::WorkflowExecutionError> {
        let runner = {
            let mut cache = self.cache.lock().await;
            cache.remove(tenant_id).map(Entry::stop)
        };
        match runner {
            Some(r) => {
                info!(
                    tenant_id = %tenant_id,
                    "evicting tenant runner (explicit)"
                );
                r.shutdown_services().await?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// CLOACINA-T-0581: eviction with a limited drain. Returns an `EvictOutcome`:
    /// clean drain, timeout, shutdown error, or no entry. On a timeout, the cache
    /// has already removed the runner. Its `shutdown_services()` future goes on in
    /// the background, with no await.
    pub async fn evict_with_timeout(
        &self,
        tenant_id: &str,
        drain_timeout: std::time::Duration,
    ) -> EvictOutcome {
        let runner = {
            let mut cache = self.cache.lock().await;
            cache.remove(tenant_id).map(Entry::stop)
        };
        Self::drain(tenant_id, runner, drain_timeout).await
    }

    /// CLOACINA-T-1129: stops the runner of `tenant_id` when the cache made it for
    /// a schema that is not the schema of oid `current_oid`. That occurs when a
    /// user deleted the tenant and made it again. A runner with no known oid takes
    /// `current_oid` and stays. Returns the outcome. `Missing` when the runner
    /// stays or when there is no runner.
    pub async fn evict_if_remade(
        &self,
        tenant_id: &str,
        current_oid: i64,
        drain_timeout: std::time::Duration,
    ) -> EvictOutcome {
        let runner = {
            let mut cache = self.cache.lock().await;
            let remade = match cache.get_mut(tenant_id) {
                Some(entry) if entry.schema_oid.is_none() => {
                    entry.schema_oid = Some(current_oid);
                    false
                }
                Some(entry) => entry.schema_oid != Some(current_oid),
                None => false,
            };
            if remade {
                cache.remove(tenant_id).map(Entry::stop)
            } else {
                None
            }
        };
        if runner.is_some() {
            info!(
                tenant_id = %tenant_id,
                "tenant schema was dropped and made again; its old runner is stopped"
            );
        }
        Self::drain(tenant_id, runner, drain_timeout).await
    }

    /// Shuts down `runner` within `drain_timeout` (CLOACINA-T-0581).
    async fn drain(
        tenant_id: &str,
        runner: Option<Arc<DefaultRunner>>,
        drain_timeout: std::time::Duration,
    ) -> EvictOutcome {
        match runner {
            None => EvictOutcome::Missing,
            Some(r) => {
                let tenant_owned = tenant_id.to_string();
                match tokio::time::timeout(drain_timeout, r.shutdown_services()).await {
                    Ok(Ok(())) => {
                        info!(
                            tenant_id = %tenant_owned,
                            "tenant runner drained within timeout"
                        );
                        EvictOutcome::Drained
                    }
                    Ok(Err(e)) => {
                        warn!(
                            tenant_id = %tenant_owned,
                            %e,
                            "tenant runner shutdown returned error"
                        );
                        EvictOutcome::ShutdownError(e.to_string())
                    }
                    Err(_) => {
                        warn!(
                            tenant_id = %tenant_owned,
                            drain_timeout_s = drain_timeout.as_secs(),
                            "tenant runner shutdown exceeded drain timeout; proceeding (CLOACI-T-0581)"
                        );
                        EvictOutcome::Timeout
                    }
                }
            }
        }
    }

    /// Shuts down each cached runner. The graceful shutdown of the server calls
    /// it. Returns a map of `tenant_id -> shutdown_result`. Thus the caller can
    /// log the failures, and the first failure does not stop the others.
    pub async fn shutdown_all(&self) -> HashMap<String, Result<(), String>> {
        let runners: Vec<(String, Arc<DefaultRunner>)> = {
            let mut cache = self.cache.lock().await;
            cache.drain().map(|(t, e)| (t, e.stop())).collect()
        };
        let mut results = HashMap::with_capacity(runners.len());
        for (tenant_id, runner) in runners {
            let r = runner.shutdown_services().await.map_err(|e| e.to_string());
            results.insert(tenant_id, r);
        }
        results
    }

    /// The tenants that have a runner here.
    pub async fn tenant_ids(&self) -> Vec<String> {
        self.cache.lock().await.keys().cloned().collect()
    }

    /// `true` if `tenant_id` has a runner here.
    pub async fn contains(&self, tenant_id: &str) -> bool {
        self.cache.lock().await.contains_key(tenant_id)
    }

    /// The number of cached runners now. A helper for tests and observability.
    pub async fn len(&self) -> usize {
        self.cache.lock().await.len()
    }

    /// `true` if the cache holds no runners. A helper for tests.
    pub async fn is_empty(&self) -> bool {
        self.len().await == 0
    }
}

/// Makes sure that `tenant_id` has a live runner on this replica
/// (CLOACINA-T-1031). The global runner serves the `public` tenant, so that
/// tenant needs no runner.
pub async fn ensure_runner(state: &crate::AppState, tenant_id: &str) -> Result<(), String> {
    if tenant_id == "public" {
        return Ok(());
    }
    let database = state
        .tenant_databases
        .resolve(tenant_id, &state.database)
        .await
        .map_err(|e| format!("tenant database: {e}"))?;
    state
        .tenant_runners
        .get_or_create(tenant_id, database)
        .await
        .map(|_| ())
        .map_err(|e| format!("tenant runner: {e}"))
}

/// [`ensure_runner`] for each tenant of `tenants`. The function logs a tenant
/// that fails, and the others go on. Returns how many runners it made.
pub async fn ensure_runners(state: &crate::AppState, tenants: &[String]) -> usize {
    let mut made = 0;
    for tenant in tenants {
        if tenant == "public" || state.tenant_runners.contains(tenant).await {
            continue;
        }
        match ensure_runner(state, tenant).await {
            Ok(()) => made += 1,
            Err(e) => warn!(
                tenant_id = %tenant,
                error = %e,
                "tenant runner not started; its schedules do not fire until the next pass"
            ),
        }
    }
    made
}

/// One pass (CLOACINA-T-1031). It makes a runner for each tenant schema that
/// has none. It removes the runner of a schema that does not exist now: a
/// tenant deleted through another replica.
// Cognitive complexity 27 (limit 25), 6 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn run_pass(state: &crate::AppState) {
    // Read the held set before the list: a tenant made after the list was
    // read is then not taken for a deleted one.
    let held_before = state.tenant_runners.tenant_ids().await;
    let tenants = match cloacina::database::DatabaseAdmin::new(state.database.clone())
        .list_tenant_schemas()
        .await
    {
        Ok(tenants) => tenants,
        Err(e) => {
            warn!(error = %e, "tenant runners: could not list tenant schemas; retrying next pass");
            return;
        }
    };
    let (made, stopped) = apply_tenant_list(state, &held_before, &tenants).await;
    if made > 0 || stopped > 0 {
        info!(
            made,
            stopped,
            tenants = tenants.len(),
            "tenant runners brought in line with the tenant schemas"
        );
    } else {
        debug!(tenants = tenants.len(), "tenant runners: nothing to do");
    }
}

/// Makes the runners agree with `tenants`, the tenant schemas that exist.
/// `held_before` holds the tenants that had a runner before the list read.
///
/// A tenant of `held_before` that is not in `tenants` loses its runner and its
/// cached database. A held tenant in `tenants` loses them too in one case. A
/// user dropped its schema and made it again after the cache made its runner
/// (CLOACINA-T-1129: another oid). Each tenant in `tenants` with no runner
/// gets one. Returns the runners made and the runners stopped.
// Cognitive complexity 26 (limit 25), 12 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn apply_tenant_list(
    state: &crate::AppState,
    held_before: &[String],
    tenants: &[String],
) -> (usize, usize) {
    let mut stopped = 0;
    for gone in held_before.iter().filter(|held| !tenants.contains(held)) {
        let outcome = state
            .tenant_runners
            .evict_with_timeout(gone, state.tenant_deletion_drain_timeout)
            .await;
        state.tenant_databases.evict(gone).await;
        if outcome.was_present() {
            stopped += 1;
            info!(tenant_id = %gone, "tenant schema is gone; its runner is stopped");
        }
    }
    let kept: Vec<String> = held_before
        .iter()
        .filter(|held| tenants.contains(held))
        .cloned()
        .collect();
    match schema_oids(&state.database, kept).await {
        Ok(oids) => {
            for (tenant, oid) in oids {
                let outcome = state
                    .tenant_runners
                    .evict_if_remade(&tenant, oid, state.tenant_deletion_drain_timeout)
                    .await;
                if outcome.was_present() {
                    state.tenant_databases.evict(&tenant).await;
                    stopped += 1;
                }
            }
        }
        Err(e) => {
            warn!(error = %e, "tenant runners: could not read schema oids; retrying next pass");
        }
    }
    (ensure_runners(state, tenants).await, stopped)
}

/// Starts the loop that keeps a runner for each tenant (CLOACINA-T-1031). The
/// first pass runs at once. Thus, after a restart, the schedules of each
/// tenant fire again with no call for that tenant. Each replica runs the loop,
/// because each replica holds its own runner for each tenant.
pub fn spawn(state: crate::AppState, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(RUNNER_PASS_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ticker.tick() => run_pass(&state).await,
                res = shutdown.changed() => {
                    if res.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).expect("non-zero cap")
    }

    #[tokio::test]
    async fn empty_cache_is_empty() {
        let cache = TenantRunnerCache::new(cap(8), DefaultRunnerConfig::default());
        assert!(cache.is_empty().await);
        assert_eq!(cache.len().await, 0);
    }

    #[tokio::test]
    async fn evict_missing_tenant_returns_false() {
        let cache = TenantRunnerCache::new(cap(8), DefaultRunnerConfig::default());
        let evicted = cache.evict("never-cached").await.expect("evict ok");
        assert!(!evicted);
    }

    #[tokio::test]
    async fn shared_runtime_is_stable_arc() {
        let cache = TenantRunnerCache::new(cap(8), DefaultRunnerConfig::default());
        let a = cache.shared_runtime();
        let b = cache.shared_runtime();
        // Same allocation — confirms `Arc::clone`, not a fresh `Runtime::new()`.
        assert!(Arc::ptr_eq(&a, &b));
    }
}
