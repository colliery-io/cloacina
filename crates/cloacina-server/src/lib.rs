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

//! The library of the Cloacina HTTP API server.
//!
//! This crate came out of `cloacinactl serve` (CLOACINA-T-0510). Its one entry point,
//! `run()`, starts the axum HTTP server. The server gives the APIs for auth,
//! tenant management, workflow upload and executions.
//!
//! # What the binary does
//!
//! `cloacina-server` is the server of a Cloacina deployment. At start, it
//! waits for the database and runs the migrations of `public` and of each
//! tenant schema. Then it serves the REST API, the WebSocket routes of the
//! agents, and `/metrics`. Each tenant has its own schema and its own
//! `DefaultRunner`, which schedules the workflows of the tenant. Background
//! loops run beside the API: the fleet control loop, retention, alert delivery
//! and operational metrics.
//!
//! # How it relates to the other binaries
//!
//! - `cloacinactl` is the CLI. `cloacinactl server start` resolves the
//!   settings and execs `cloacina-server`. The other nouns (`package`,
//!   `tenant`, `key`, `trigger`) call its REST API.
//! - `cloacina-compiler` compiles the packages that users upload here. The
//!   server stores the upload. The compiler builds it and writes the result
//!   back to the database, where the server loads it.
//! - `cloacina-agent` runs tenant tasks. Agents connect to the server over
//!   WebSocket. The server pushes work to them, and they report each result
//!   over REST. By default, the server runs no tenant code itself. With
//!   `--single-trust`, it can (see [`execution_mode`]).
//!
//! # Main modules
//!
//! - [`routes`]: the HTTP handlers and middleware. [`openapi`] makes the
//!   OpenAPI document from them.
//! - [`startup_migrations`] and [`db_wait`]: the start sequence.
//! - [`tenant_runner_cache`] and [`package_load`]: the live runner of each
//!   tenant, and the load of its packages.
//! - [`fleet_executor`], [`fleet_coordinator`], [`agent_registry`],
//!   [`fleet_sweep`], [`fleet_poll_dispatcher`] and [`reactor_assigner`]: work
//!   sent to the agent fleet, and the roster of agents.
//! - [`actuator`] and [`autoscaler`]: the size of each tenant's agent pools.
//! - [`identity`], [`oidc`], [`priority_authority`] and [`secrets`]: who a
//!   caller is and what it may do.
//! - [`retention`], [`alerts`], [`delivery_sink`], [`ops_metrics`],
//!   [`task_logs`] and [`task_output`]: run history, notifications and
//!   operational data.

/// Installs the process default rustls crypto provider (aws-lc-rs). Call it
/// once, at the start of `main`, before the process makes a TLS client.
///
/// CLOACINA-T-1030: rustls has both ring and aws-lc-rs compiled in (see
/// Cargo.toml). With no process default, rustls panics when a client asks it
/// to select one. The client of the Kubernetes fleet actuator does this at
/// start. A second call does nothing.
pub fn install_default_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

pub mod actuator;
pub mod agent_registry;
pub mod alerts;
pub mod autoscaler;
pub mod db_wait;
pub mod delivery_sink;
pub mod execution_mode;
pub mod fleet_coordinator;
pub mod fleet_executor;
pub mod fleet_poll_dispatcher;
pub mod fleet_sweep;
pub mod identity;
pub mod oidc;
pub mod openapi;
pub mod ops_metrics;
pub mod package_load;
pub mod package_sources;
pub mod placement_check;
pub mod priority_authority;
pub mod reactor_assigner;
mod reactor_metrics;
pub mod retention;
pub mod routes;
pub mod secrets;
pub mod startup_migrations;
pub mod task_logs;
pub mod task_output;
pub mod tenant_provision;
pub mod tenant_runner_cache;
pub mod tenants_file;
pub mod upload_limit;

/// The CORS settings (CLOACINA-T-0643 / REQ-009). CORS is off until the
/// operator sets at least one allowed origin. Browser clients (the TS SDK and
/// the UI) need this explicit opt-in.
#[derive(Debug, Clone, Default)]
pub struct CorsConfig {
    /// Exact origins allowed (e.g. `https://ops.example.com`), or `*` for any.
    pub allowed_origins: Vec<String>,
    /// The HTTP methods that a preflight allows. Empty: GET, POST, DELETE, OPTIONS.
    pub allowed_methods: Vec<String>,
    /// The request headers that a preflight allows. Empty: authorization, content-type.
    pub allowed_headers: Vec<String>,
}

impl CorsConfig {
    /// Builds the tower-http layer, or gives `None` when CORS is off.
    /// An origin, method or header that does not parse stops the start.
    pub fn layer(&self) -> Result<Option<tower_http::cors::CorsLayer>> {
        use tower_http::cors::{AllowOrigin, CorsLayer};

        if self.allowed_origins.is_empty() {
            return Ok(None);
        }

        let origins = if self.allowed_origins.iter().any(|o| o == "*") {
            AllowOrigin::any()
        } else {
            let parsed: Vec<axum::http::HeaderValue> = self
                .allowed_origins
                .iter()
                .map(|o| {
                    o.parse()
                        .with_context(|| format!("invalid CORS origin: {o}"))
                })
                .collect::<Result<_>>()?;
            AllowOrigin::list(parsed)
        };

        let methods: Vec<axum::http::Method> = if self.allowed_methods.is_empty() {
            vec![
                axum::http::Method::GET,
                axum::http::Method::POST,
                axum::http::Method::DELETE,
                axum::http::Method::OPTIONS,
            ]
        } else {
            self.allowed_methods
                .iter()
                .map(|m| {
                    m.to_uppercase()
                        .parse()
                        .with_context(|| format!("invalid CORS method: {m}"))
                })
                .collect::<Result<_>>()?
        };

        let headers: Vec<axum::http::HeaderName> = if self.allowed_headers.is_empty() {
            vec![
                axum::http::header::AUTHORIZATION,
                axum::http::header::CONTENT_TYPE,
            ]
        } else {
            self.allowed_headers
                .iter()
                .map(|h| {
                    h.parse()
                        .with_context(|| format!("invalid CORS header: {h}"))
                })
                .collect::<Result<_>>()?
        };

        Ok(Some(
            CorsLayer::new()
                .allow_origin(origins)
                .allow_methods(methods)
                .allow_headers(headers),
        ))
    }
}

use anyhow::{Context, Result};
use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::{info, warn};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

use cloacina::computation_graph::registry::EndpointRegistry;
use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::database::Database;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::security::SecurityConfig;

/// The interval at which the reactor-ownership watchdog asserts the locks of
/// this replica again (CLOACINA-T-0851 / ADR CLOACINA-A-0012 Amendment 1).
const REACTOR_OWNERSHIP_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// The number of checks in sequence that cannot verify ownership before the
/// watchdog thinks that it has LOST ownership. It then halts the reactors.
///
/// The product of these two constants is the largest window (about 15 s) in
/// which a replica can run a reactor of a different replica. In that
/// window, the replica has lost its locks and does not know it. A lower
/// tolerance makes the window shorter. But then a usual transient database
/// error stops healthy reactors. A higher tolerance does the opposite. Change
/// the two constants together, and keep this trade in mind.
const REACTOR_OWNERSHIP_INDETERMINATE_TOLERANCE: u32 = 3;

/// The number of connections in the pool of one tenant on one replica
/// (CLOACINA-T-1080: the server role does not change it).
pub const TENANT_POOL_SIZE: u32 = 2;

/// A cache of the database connections of each tenant, for schema isolation.
///
/// Each tenant gets a small connection pool on its PostgreSQL schema. The cache
/// opens the pool at the first request for the tenant. The first open migrates
/// the tenant schema (CLOACINA-T-1093).
pub struct TenantDatabaseCache {
    databases: tokio::sync::RwLock<std::collections::HashMap<String, Database>>,
    database_url: String,
    /// The own pool of `public` (CLOACINA-T-1080). `None`: `public` resolves to
    /// the admin pool that the caller gives to [`Self::resolve`].
    public: Option<Database>,
}

impl TenantDatabaseCache {
    pub fn new(database_url: String) -> Self {
        Self {
            databases: tokio::sync::RwLock::new(std::collections::HashMap::new()),
            database_url,
            public: None,
        }
    }

    /// Gives this cache with the own pool of `public` (CLOACINA-T-1080). This is
    /// the pool of the server on `public`, with `public$server`.
    pub fn with_public(mut self, public: Database) -> Self {
        self.public = Some(public);
        self
    }

    /// Gets or makes the `Database` on the schema of the tenant.
    ///
    /// For "public": the own pool of `public`, or the admin database when this
    /// cache has no such pool.
    pub async fn resolve(
        &self,
        tenant_id: &str,
        admin_db: &Database,
    ) -> Result<Database, cloacina::database::connection::DatabaseError> {
        if tenant_id == "public" {
            return Ok(self.public.clone().unwrap_or_else(|| admin_db.clone()));
        }

        // Fast path: check read lock
        {
            let cache = self.databases.read().await;
            if let Some(db) = cache.get(tenant_id) {
                return Ok(db.clone());
            }
        }

        // CLOACINA-T-1093: the first open of a tenant on this replica brings
        // its schema to this binary's migrations, before a runner or a route
        // uses it. A failure caches nothing, so the next call tries again.
        crate::startup_migrations::migrate_tenant_on_first_open(admin_db, tenant_id)
            .await
            .map_err(cloacina::database::connection::DatabaseError::Migration)?;

        // Slow path: create and cache. CLOACINA-T-1080: each connection is
        // the admin user and takes the tenant's server role with `SET ROLE`
        // at each checkout, so Postgres refuses a query outside the tenant's
        // tables. The role is made with the tenant and at each migration run
        // of its schema (the first open above included).
        let db = cloacina::database::open_tenant_database(
            &self.database_url,
            tenant_id,
            TENANT_POOL_SIZE,
        )?;

        let mut cache = self.databases.write().await;
        // Double-check after acquiring write lock
        if let Some(existing) = cache.get(tenant_id) {
            return Ok(existing.clone());
        }
        cache.insert(tenant_id.to_string(), db.clone());
        Ok(db)
    }

    /// CLOACINA-T-0581: removes the cached `Database` of a tenant. The tenant
    /// teardown calls it. After the teardown drops the schema, the cached pool is
    /// stale, and nothing must use it again. Returns `true` if the cache had an
    /// entry.
    pub async fn evict(&self, tenant_id: &str) -> bool {
        let mut cache = self.databases.write().await;
        cache.remove(tenant_id).is_some()
    }
}

/// The DAL of the own pool of each tenant, for the graph scheduler
/// (CLOACINA-T-1080). The reactors and accumulators of a tenant keep their
/// state, firings and recovery events in the schema of the tenant. The runner
/// of the tenant reads its firings there.
pub struct ServerTenantDals {
    cache: Arc<TenantDatabaseCache>,
    admin_db: Database,
}

impl ServerTenantDals {
    pub fn new(cache: Arc<TenantDatabaseCache>, admin_db: Database) -> Self {
        Self { cache, admin_db }
    }
}

#[async_trait::async_trait]
impl cloacina::computation_graph::scheduler::TenantDals for ServerTenantDals {
    async fn dal_for(&self, tenant: &str) -> Result<cloacina::dal::unified::DAL, String> {
        self.cache
            .resolve(tenant, &self.admin_db)
            .await
            .map(cloacina::dal::unified::DAL::new)
            .map_err(|e| e.to_string())
    }
}

/// `/ready` needs the database only (CLOACINA-T-1232).
impl axum::extract::FromRef<AppState> for Database {
    fn from_ref(state: &AppState) -> Self {
        state.database.clone()
    }
}

/// The shared state of the application. All route handlers can read it.
#[derive(Clone)]
pub struct AppState {
    pub database: Database,
    pub runner: Arc<DefaultRunner>,
    pub key_cache: Arc<crate::routes::auth::KeyCache>,
    pub endpoint_registry: EndpointRegistry,
    pub graph_scheduler: Arc<ComputationGraphScheduler>,
    /// Substrate (COLLIERY-I-0114): the in-process registry of the WS recipients
    /// that have a connection now. It is the sink of the `DeliveryRelay` of this
    /// replica.
    pub delivery_sink: Arc<crate::delivery_sink::WsDeliverySink>,
    /// Substrate (COLLIERY-I-0114): the wake handle of the local `DeliveryRelay`.
    /// Producers (the CLI and agent handlers) wake it after an enqueue and at a
    /// resync after a reconnect. For work on the same replica, this skips the
    /// LISTEN/NOTIFY round trip.
    pub delivery_wake: cloacina::delivery::WakeHandle,
    /// The roster of the agent fleet (COLLIERY-I-0113 / CLOACINA-T-0631). CLOACINA-T-0916:
    /// the `fleet_agents` table holds it. Thus registration, heartbeats, selection
    /// and reclaim are correct across replicas. The `FleetExecutor` (CLOACINA-T-0633) reads
    /// it to select an agent by capacity. It holds the one-time secret-key pools
    /// of this replica (D-5).
    pub agent_registry: Arc<crate::agent_registry::AgentRegistry>,
    /// Fleet (CLOACINA-T-0633): the meeting point of the `FleetExecutor` and the
    /// `POST /v1/agent/result` route of the agent. The executor registers a
    /// oneshot before it enqueues a work packet. `report_result` sends the
    /// `AgentResultRequest` that arrives to the executor that waits.
    pub fleet_coordinator: Arc<crate::fleet_coordinator::FleetCoordinator>,
    pub security_config: SecurityConfig,
    /// Short-lived WebSocket auth tickets (single use, with a TTL).
    /// CLOACINA-T-0916: the database holds them, so any replica can redeem one.
    pub ws_tickets: Arc<crate::routes::auth::WsTicketStore>,
    /// The Prometheus metrics handle that renders `/metrics`.
    pub metrics_handle: metrics_exporter_prometheus::PrometheusHandle,
    /// The cache of the database connections of each tenant, for schema isolation.
    pub tenant_databases: Arc<TenantDatabaseCache>,
    /// CLOACINA-T-0580: the cache of the `DefaultRunner` of each tenant, which
    /// runs the workflows of that tenant. Each cached runner shares one inventory
    /// `Runtime` through `Arc`. The runners differ only in their `Database`
    /// (schema) and lifecycle state. Each tenant has a runner from server start
    /// until the operator deletes the tenant (CLOACINA-T-1031).
    pub tenant_runners: Arc<crate::tenant_runner_cache::TenantRunnerCache>,
    /// CLOACINA-T-0581: the maximum wall-clock time of the runner evict in a
    /// tenant teardown. After this time, the cache drops the runner and does not
    /// wait for the graceful shutdown to end. A task that ignores the cooperative
    /// cancel then fails at its next database write, after the schema drop.
    pub tenant_deletion_drain_timeout: std::time::Duration,
    /// CLOACINA-T-0639: the heartbeat interval (seconds) that the server tells
    /// fleet agents at register. Agents send a heartbeat at this rate. The
    /// liveness sweeper uses the same value for its tick and its dead-after
    /// limit. The operator sets it with `--agent-heartbeat-interval-s`.
    pub agent_heartbeat_interval_seconds: u32,
    /// CLOACINA-T-0808: the default limit on agent capacity for the platform. The
    /// provision and the autoscaler of a tenant stay at or below it, unless
    /// `agent_capacity_limits` has an exception for the tenant. The operator sets
    /// it with `CLOACINA_DEFAULT_MAX_AGENTS` (default 4).
    pub default_max_agents: u32,
    /// CLOACINA-T-0812: the number of agents to provision when an operator makes
    /// a tenant. At tenant create, the handler sets the `desired_count` of the new
    /// tenant to `min(initial_agents, default_max_agents)` (best effort). Then the
    /// CLOACINA-T-0811 control loop and the CLOACINA-T-0810 actuator start the agents. The operator
    /// sets it with `CLOACINA_INITIAL_AGENTS` (default 1). `0` turns off this
    /// provision.
    pub initial_agents: u32,
    /// The authorization table (CLOACINA-T-1055): one row for each route. The
    /// `guard` middleware reads it. The server builds it once at start. A route
    /// with no row stops the start, and the guard refuses a request to it.
    pub authz_table: Arc<crate::routes::authz::AuthzTable>,
    /// CLOACINA-T-0789/0790: the OIDC relying party, when the operator sets an
    /// issuer (`CLOACINA_OIDC_*`) and discovery succeeds. `None`: OIDC login is off.
    pub oidc: Option<Arc<crate::oidc::OidcProvider>>,
    /// CLOACINA-T-0791: the allowlist that maps OIDC claims to a tenant and a role.
    /// The god key owns it.
    pub oidc_policy: Arc<crate::oidc::MappingPolicy>,
    /// CLOACINA-T-0790: the short-lived state of the OIDC logins in progress (state, nonce, PKCE).
    pub oidc_login: Arc<crate::oidc::LoginFlowStore>,
    /// CLOACINA-T-1522: the sign-in tabs of the UI connect page
    /// (`--ui-login-methods`), in order. `None`: the operator set no list.
    pub ui_login_methods: Option<Arc<[cloacina_api_types::LoginMethod]>>,
    /// CLOACINA-T-0923: the brute-force throttle settings of `/v1/auth/local/login`
    /// (COLLIERY-I-0117 OQ-13). The server reads them once from the environment at start.
    /// The counters are in the database, so a lockout holds across replicas.
    pub login_throttle: crate::routes::local_auth::LoginThrottleConfig,
    /// CLOACINA-T-0810: the fleet actuator. It moves the count of running agents of
    /// each tenant to its `desired_count`. `CLOACINA_FLEET_ACTUATOR` selects it.
    /// At start, the substrate guard validates it and stops the start on a fault.
    /// When actuation is off, it is `NoopActuator` (kind `"none"`), and the
    /// reconcile loop does not run.
    pub fleet_actuator: Arc<dyn crate::actuator::FleetActuator>,
    /// CLOACINA-T-1075: how the reconcilers of this server load packages. With
    /// [`PackageLoadMode::MetadataOnly`](cloacina::registry::PackageLoadMode),
    /// the workflow routes tell why the server does not load a built package
    /// that has no document.
    pub package_load_mode: cloacina::registry::PackageLoadMode,
    /// CLOACINA-T-1485: the default and the cap of the build limits of a
    /// package. The server refuses an upload whose `[metadata.build]` is over a
    /// cap.
    /// `None`: tenant builds are off, and no cap applies.
    pub build_policy: Option<cloacina::cloacina_workflow_plugin::BuildPolicy>,
}

/// The environment variable that sets the ageing interval of work that
/// waits, in seconds (CLOACINA-T-1045). The server flag
/// `--priority-aging-interval-s` reads it too (CLOACINA-T-1123).
pub const PRIORITY_AGING_INTERVAL_ENV: &str = "CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS";

/// The ageing interval in seconds that `--priority-aging-interval-s` sets
/// at start. `u64::MAX`: not set.
static PRIORITY_AGING_INTERVAL_SECONDS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

/// Sets the ageing interval of work that waits (`--priority-aging-interval-s`,
/// CLOACINA-T-1123). The server calls it once at start, before it makes the
/// runners. `0` switches ageing off.
pub fn set_priority_aging_interval_seconds(seconds: u64) -> Result<(), String> {
    if seconds == u64::MAX {
        return Err(format!(
            "--priority-aging-interval-s must be below {} seconds",
            u64::MAX
        ));
    }
    PRIORITY_AGING_INTERVAL_SECONDS.store(seconds, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// The ageing interval of work that waits (CLOACINA-T-1045). This is the
/// value that `--priority-aging-interval-s` sets at start. A server that
/// starts without its command line (a test, or an embed) uses
/// [`PRIORITY_AGING_INTERVAL_ENV`] in seconds, or two minutes. `0` switches
/// ageing off.
pub fn priority_aging_interval() -> std::time::Duration {
    match PRIORITY_AGING_INTERVAL_SECONDS.load(std::sync::atomic::Ordering::Relaxed) {
        u64::MAX => priority_aging_interval_from_env(),
        seconds => std::time::Duration::from_secs(seconds),
    }
}

/// The ageing interval from [`PRIORITY_AGING_INTERVAL_ENV`], or two minutes.
/// When the value is not a whole number of seconds, the server logs a warning
/// and uses two minutes.
pub fn priority_aging_interval_from_env() -> std::time::Duration {
    parse_priority_aging_interval(std::env::var(PRIORITY_AGING_INTERVAL_ENV).ok().as_deref())
}

pub(crate) fn parse_priority_aging_interval(raw: Option<&str>) -> std::time::Duration {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => cloacina_api_types::DEFAULT_PRIORITY_AGING_INTERVAL,
        Some(value) => match value.parse::<u64>() {
            Ok(seconds) => std::time::Duration::from_secs(seconds),
            Err(_) => {
                warn!(
                    "{PRIORITY_AGING_INTERVAL_ENV}='{value}' is not a whole number of seconds; \
                     the default of 120 applies"
                );
                cloacina_api_types::DEFAULT_PRIORITY_AGING_INTERVAL
            }
        },
    }
}

/// Builds the base `DefaultRunnerConfig` of each tenant runner in
/// `TenantRunnerCache` (CLOACINA-T-0580). It uses the same
/// `registry_storage_backend` as the admin runner. The reconcile interval
/// follows the operator override.
fn runner_config_for_tenant_cache(
    reconcile_interval: Option<std::time::Duration>,
    default_executor: &str,
    require_signatures: bool,
    verification_org_id: Option<uuid::Uuid>,
    // CLOACINA-T-1062: the admin database, where the trusted keys are. A
    // tenant's reconciler reads signature rows from the tenant's schema and
    // the keys that sign them from here.
    signature_trust_database: Option<Database>,
    context_limits: cloacina::executor::ContextSizeLimits,
    // CLOACINA-T-1075: how each tenant's reconciler loads a package. The same
    // for every tenant, `public` included.
    package_load_mode: cloacina::registry::PackageLoadMode,
) -> cloacina::DefaultRunnerConfig {
    let mut builder = cloacina::DefaultRunnerConfig::builder();
    builder = builder.registry_storage_backend("database");
    // CLOACINA-T-1045: one server-wide ageing interval for waiting work.
    builder = builder.priority_aging_interval(priority_aging_interval());
    builder = builder.package_load_mode(package_load_mode);
    // CLOACINA-T-1081: a tenant's in-process task reads only the secrets its
    // package declares.
    builder = builder.secret_grants(cloacina::security::SecretGrantMode::Declared);
    // CLOACINA-T-1047: one server-wide limit on the size of a task context.
    builder = builder
        .context_warn_bytes(context_limits.warn_bytes)
        .context_max_bytes(context_limits.max_bytes);
    if let Some(interval) = reconcile_interval {
        builder = builder.registry_reconcile_interval(interval);
    }
    // CLOACINA-T-0640: carry the configured default executor onto per-tenant
    // runners so their dispatcher sends tenant tasks to the same executor (and
    // a dispatcher exists at all, which `register_executor` requires).
    builder = builder.default_executor(default_executor);
    // CLOACINA-T-1037: the same signature requirement as the admin runner, so
    // a tenant's reconciler makes the same signature check on load.
    // CLOACINA-T-1062: with the database of the trusted keys.
    builder = builder
        .require_signatures(require_signatures)
        .verification_org_id(verification_org_id.map(cloacina::UniversalUuid::from))
        .signature_trust_database(signature_trust_database);
    builder
        .build()
        .expect("default tenant runner config builds cleanly")
}

/// Runs the API server until a signal tells it to stop.
///
/// It checks the settings and connects to the database. It waits up to
/// `database_wait_timeout` for the database. It runs the migrations, and starts
/// the runners, the fleet executor and the background loops. It serves the
/// HTTP API on `bind`, and `/metrics` on `metrics_bind` when it has a value. It
/// returns after a graceful shutdown, or with the first error that stops the
/// start.
///
/// Each argument is one server setting. `main` resolves them from the
/// command line, the environment and the defaults.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    home: std::path::PathBuf,
    bind: SocketAddr,
    // CLOACINA-T-1025: when set, `/metrics` is served only on this address and
    // the main listener answers 404 for it. `None` keeps `/metrics` on `bind`.
    metrics_bind: Option<SocketAddr>,
    database_url: String,
    verbose: bool,
    bootstrap_key: Option<String>,
    require_signatures: bool,
    verification_org_id: Option<uuid::Uuid>,
    reconcile_interval: Option<std::time::Duration>,
    tenant_runner_cache_size: usize,
    tenant_deletion_drain_timeout: std::time::Duration,
    log_retention_days: u64,
    // Where tenant code runs (CLOACINA-T-1075): the single-trust setting, the
    // executor every task is dispatched to (CLOACINA-T-0640) and how packages
    // load. `main` resolves it with `ExecutionMode::resolve`; the executor key
    // is validated against the registered executors at boot.
    execution_mode: crate::execution_mode::ExecutionMode,
    // Fleet agent liveness tuning (CLOACINA-T-0639). `agent_heartbeat_interval_s`
    // is advertised to agents (their heartbeat cadence) and is the sweeper's
    // tick rate; the sweeper marks an agent dead after `agent_liveness_misses`
    // missed beats (dead-after = interval × misses). Defaults (15, 3) reproduce
    // the prior hardcoded 15s/45s.
    agent_heartbeat_interval_s: u32,
    agent_liveness_misses: u32,
    // CLOACINA-T-1014: the default and the maximum time limit of a fleet task.
    // A task with a limit of its own gets that limit, capped at the maximum.
    fleet_task_time_limits: crate::fleet_executor::FleetTaskTimeLimits,
    // CLOACINA-T-1064: how long a fleet task waits, per attempt, while agents
    // cannot fetch its package artifact. Zero: no wait.
    fleet_artifact_fetch_wait: std::time::Duration,
    // CLOACINA-T-1047: the warning and the hard limit on the size of a task
    // context, for every runner and the fleet executor of this server.
    context_limits: cloacina::executor::ContextSizeLimits,
    // CORS opt-in (CLOACINA-T-0643 / REQ-009). Disabled unless at least one
    // allowed origin is configured.
    cors: CorsConfig,
    // Retention of run history and acked outbox rows (CLOACINA-T-1023).
    retention: retention::RetentionConfig,
    // CLOACINA-T-1035: how long to wait at start for the database to accept
    // a connection. Zero means one try.
    database_wait_timeout: std::time::Duration,
) -> Result<()> {
    // Validate CORS config before any heavy startup work.
    let cors_layer = cors.layer()?;
    // CLOACINA-A-0018: `--require-signatures` with no `--verification-org-id`
    // is a valid posture. Each tenant then trusts only its own keys.
    // CLOACINA-T-1055: every route has a row in the authorization table, or
    // the server does not start. Checked before any heavy start-up work.
    check_route_coverage(&crate::routes::authz::build_authz_table())
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    // A rule of the OIDC map that does not parse (CLOACINA-T-1231), or with a
    // role that is not `read`, `write` or `admin`, stops the start: to skip
    // it would change which rule wins.
    crate::oidc::MappingPolicy::check(&std::env::var("CLOACINA_OIDC_MAP").unwrap_or_default())
        .map_err(|e| anyhow::anyhow!("CLOACINA_OIDC_MAP: {e}"))?;

    // CLOACINA-T-0582: enable strict search_path checking on the server.
    // Adds a `current_schema()` round-trip on every tenant-scoped
    // connection acquire, catching silent search_path drift. The daemon
    // (single-tenant per ADR-0005) leaves this off to avoid the cost.
    cloacina::database::connection::set_strict_search_path(true);

    // Register the Python runtime in cloacina core's dispatch slot so the
    // reconciler can load uploaded Python-language packages. The compiler
    // service deliberately never does this — it has no business touching
    // Python. See CLOACINA-T-0529.
    cloacina_python::install();

    // Set up logging (file + stderr, same as daemon)
    std::fs::create_dir_all(&home)
        .with_context(|| format!("Failed to create home: {}", home.display()))?;

    let logs_dir = home.join("logs");
    std::fs::create_dir_all(&logs_dir)
        .with_context(|| format!("Failed to create logs dir: {}", logs_dir.display()))?;

    let filter = if verbose {
        EnvFilter::new("debug")
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))
    };

    // Daily-rotated file appender with optional retention via
    // `max_log_files`. `log_retention_days == 0` disables pruning per
    // operator opt-out; otherwise the appender keeps the most recent N
    // files. CLOACINA-T-0592.
    let mut log_builder = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("cloacina-server")
        .filename_suffix("log");
    if log_retention_days > 0 {
        log_builder = log_builder.max_log_files(log_retention_days as usize);
    }
    let file_appender = log_builder.build(&logs_dir).with_context(|| {
        format!(
            "Failed to build rolling log appender in {}",
            logs_dir.display()
        )
    })?;
    let (non_blocking, _guard) = tracing_appender::non_blocking(file_appender);

    // Build the base subscriber with stderr + file layers
    // CLOACINA-T-1024: stderr is text, or JSON when `--log-format json`.
    let stderr_layer = match task_logs::log_format() {
        cloacina::task_logs::LogFormat::Text => fmt::layer().with_writer(std::io::stderr).boxed(),
        cloacina::task_logs::LogFormat::Json => {
            fmt::layer().json().with_writer(std::io::stderr).boxed()
        }
    };
    let subscriber = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer)
        .with(fmt::layer().json().with_writer(non_blocking));

    // Conditionally add OpenTelemetry tracing layer
    #[cfg(feature = "telemetry")]
    {
        if std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").is_ok() {
            use opentelemetry::trace::TracerProvider;

            let service_name =
                std::env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "cloacina".to_string());

            let otlp_exporter = opentelemetry_otlp::SpanExporter::builder()
                .with_tonic()
                .build()
                .context("Failed to create OTLP exporter")?;

            let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
                .with_batch_exporter(otlp_exporter)
                .with_resource(
                    opentelemetry_sdk::Resource::builder()
                        .with_service_name(service_name)
                        .build(),
                )
                .build();

            let tracer = provider.tracer("cloacina");
            let otel_layer = tracing_opentelemetry::layer().with_tracer(tracer);

            subscriber.with(otel_layer).init();
            // Provider is kept alive by the global registry
            opentelemetry::global::set_tracer_provider(provider);
        } else {
            subscriber.init();
        }
    }

    #[cfg(not(feature = "telemetry"))]
    {
        subscriber.init();
    }

    info!("Starting API server");
    info!("  Bind:     {}", bind);
    info!("  Database: {}", mask_db_url(&database_url));
    info!("  Home:     {}", home.display());
    warn!(
        "Server running without TLS -- use a TLS-terminating reverse proxy (nginx, Caddy, Envoy) in production"
    );

    // Initialize Prometheus metrics recorder
    let metrics_builder = metrics_exporter_prometheus::PrometheusBuilder::new();
    let metrics_handle = metrics_builder
        .install_recorder()
        .context("Failed to install Prometheus metrics recorder")?;

    // Register metric descriptions
    metrics::describe_counter!(
        "cloacina_workflows_total",
        "Total workflow executions by status, reason, workflow and tenant. \
         reason is `ok` on success, or a bounded failure category \
         (currently `dependency_failed`) on failure. workflow is the workflow \
         name, at most 100 names per tenant and `other` after that. tenant is \
         the tenant schema (`public` for the default one)."
    );
    metrics::describe_counter!(
        "cloacina_tasks_total",
        "Total task attempts by status, reason, workflow and tenant, counted \
         where the result is written, for the in-process and the fleet \
         executor. status is `completed`, `failed` or `retried`. \
         reason is `ok` on success, or one of the bounded failure categories: \
         `task_error`, `timeout`, `validation_failed`, `infrastructure`, \
         `context_load_failed`, `context_too_large`, `task_not_found`, \
         `claim_lost`, `unknown`. \
         workflow and tenant are as on `cloacina_workflows_total`."
    );
    metrics::describe_counter!(
        "cloacina_audit_write_errors_total",
        "Total audit rows that could not be written to `audit_events`. The \
         action itself still ran; its audit row is missing."
    );
    metrics::describe_counter!(
        "cloacina_api_requests_total",
        "Total API requests by HTTP method and response status code"
    );
    metrics::describe_counter!(
        "cloacina_auth_login_attempts_total",
        "Total local-login attempts (CLOACI-T-0923). `outcome` is bounded: \
         `ok` (password verified, key minted), `denied` (unknown user, wrong \
         password, or disabled account — deliberately indistinguishable), or \
         `throttled` (refused before the password check because a throttle key \
         was locked). A sustained `denied` rate is the credential-stuffing \
         signal; `throttled` shows the defense engaging."
    );
    metrics::describe_counter!(
        "cloacina_auth_login_lockouts_total",
        "Total local-login lockouts, counted once on the lock edge rather than \
         once per refused attempt (CLOACI-T-0923). `scope` is bounded to \
         `username` | `ip`. Pairs with the `auth.login.lockout` audit event."
    );
    metrics::describe_histogram!(
        "cloacina_api_request_duration_seconds",
        "API request handler duration by HTTP method and response status code"
    );
    metrics::describe_histogram!(
        "cloacina_workflow_duration_seconds",
        "Workflow execution duration"
    );
    metrics::describe_histogram!(
        "cloacina_task_duration_seconds",
        "Task attempt duration, from the start of the dispatch to the result, \
         for the in-process and the fleet executor. A fleet task includes \
         the hand-off to the agent and the wait for its report."
    );
    metrics::describe_gauge!(
        "cloacina_active_workflows",
        "Workflow executions in Pending or Running state, by tenant. Read \
         from the database on each scheduler tick."
    );
    metrics::describe_gauge!(
        "cloacina_active_tasks",
        "Task executions in Running state, by tenant. Read from the database \
         on each scheduler tick."
    );
    metrics::describe_gauge!(
        "cloacina_waiting_tasks",
        "Tasks that wait for capacity, by tenant, agent pool (a task with \
         no pool is in `default`) and workflow priority (`priority`, 0 to \
         10, as stored on the task): status Ready and past \
         their `waiting_since`. Read from the database every 5 seconds. A \
         task that is put off because no agent had a free slot is counted \
         the whole time. A task in a retry backoff is not counted until the \
         retry is due."
    );
    metrics::describe_gauge!(
        "cloacina_oldest_waiting_task_age_seconds",
        "Seconds since the oldest waiting task began to wait \
         (`waiting_since`), by tenant, agent pool and workflow priority; 0 \
         when no task waits. Read with \
         `cloacina_waiting_tasks`."
    );
    metrics::describe_gauge!(
        "cloacina_schedule_lag_seconds",
        "Seconds since the oldest due time (`next_run_at`) of the enabled, \
         not paused cron schedules, by tenant; 0 when no schedule is due. \
         Set every second by the cron scheduler."
    );
    metrics::describe_gauge!(
        "cloacina_scheduler_runs_failing_readiness",
        "Active workflow executions whose task readiness update failed on \
         the last scheduler pass, by tenant (CLOACINA-T-1253). Such a run \
         does not move on; the other runs of the pass do. Set on every pass."
    );
    metrics::describe_counter!(
        "cloacina_scheduler_claim_attempts_total",
        "Total task claim attempts by the executor. outcome is `claimed` (claim succeeded), \
         `contended` (another runner already held the claim), `error` (the claim query \
         failed; the task stays Ready for the next tick), or `empty` (scheduler tick \
         found no ready tasks to dispatch)."
    );
    metrics::describe_counter!(
        "cloacina_scheduler_heartbeat_writes_total",
        "Total successful heartbeat writes by the executor's per-task heartbeat loop. \
         Failed heartbeats are recorded only in logs."
    );
    metrics::describe_counter!(
        "cloacina_scheduler_stale_claims_swept_total",
        "Total stale claims released by the stale-claim sweeper. Each increment \
         corresponds to one task whose runner heartbeat had expired and was reset to Ready."
    );
    metrics::describe_counter!(
        "cloacina_supervisor_restarts_total",
        "Total computation-graph supervisor restarts. Labels: graph (graph name), \
         component (`reactor` or accumulator name), reason \
         (`panic` | `error` | `shutdown_timeout`). `shutdown_timeout` is emitted \
         from the graceful-shutdown path; the supervision loop only observes \
         `panic` (JoinError::is_panic) and `error` (any other terminated handle)."
    );
    metrics::describe_gauge!(
        "cloacina_component_health",
        "Current computation-graph component health, expressed as a one-of \
         indicator. For each (graph, component) tuple the gauge is `1` on the \
         component's current state and `0` on every other state. State label is \
         bounded: `healthy | degraded | starting | stopped | crashed`. \
         Re-emitted every supervisor tick from the existing ReactorHealth / \
         AccumulatorHealth watch channels (projected via `as_state_label()`)."
    );
    metrics::describe_counter!(
        "cloacina_accumulator_events_total",
        "Total events processed by computation-graph accumulators. \
         `kind` is bounded to `passthrough | stream | polling | batch`; \
         `graph` is the deployed graph name (or `embedded` for runtimes \
         without a DAL); `accumulator` is the declared accumulator name."
    );
    metrics::describe_histogram!(
        "cloacina_accumulator_emit_duration_seconds",
        "End-to-end emit latency for each accumulator event: time from the \
         event arriving on the merge channel through `process()` + boundary \
         send + checkpoint persistence."
    );
    metrics::describe_gauge!(
        "cloacina_accumulator_buffer_depth",
        "Current internal buffer size for buffered accumulators. Meaningful \
         for `batch` and stateful `stream` kinds; `passthrough` and `polling` \
         emit `0` from runtime startup so dashboards see a stable series \
         per (graph, accumulator)."
    );
    metrics::describe_counter!(
        "cloacina_accumulator_checkpoint_writes_total",
        "Total successful checkpoint writes via `CheckpointHandle::save` or \
         `persist_boundary`. Failed writes are recorded in logs and do not \
         increment this counter."
    );
    metrics::describe_counter!(
        "cloacina_accumulator_events_dropped_total",
        "Events an accumulator dropped because it could not read them as its \
         event type (CLOACINA-T-1210). `kind` is `passthrough | stream | \
         batch`; each drop also writes a warn log with the error."
    );
    metrics::describe_counter!(
        "cloacina_reactor_fires_total",
        "Total reactor fires (graph executions). `strategy` ∈ \
         `when_any | when_all | sequential` — projects the two-axis \
         (criteria × input_strategy) design onto a single bounded label."
    );
    metrics::describe_counter!(
        "cloacina_reactor_firings_total",
        "Total `reactor_firings` rows written by the reactor on each \
         fire (CLOACI-I-0100 / T-0599). One row per fire feeds the \
         subscription poller; this counter mirrors successful row \
         writes only — DAL failures land in logs."
    );
    metrics::describe_counter!(
        "cloacina_reactor_firings_pruned_total",
        "Total `reactor_firings` rows deleted by the unified scheduler's \
         TTL prune sweep (CLOACI-I-0100 / T-0601). Unlabeled — single \
         global counter is sufficient."
    );
    metrics::describe_histogram!(
        "cloacina_reactor_fire_duration_seconds",
        "Wall-clock duration of the user's compiled graph body (the time \
         inside `(graph)(snapshot).await`). Excludes cache lookup and \
         persistence overhead."
    );
    metrics::describe_gauge!(
        "cloacina_reactor_cache_age_seconds",
        "Age in seconds of the most-recent emission per source held in the \
         reactor's input cache. Refreshed on every boundary arrival (every \
         known source is re-emitted, so sources that fall silent show \
         increasing staleness). Sources that have never emitted are absent \
         from the gauge until their first boundary."
    );
    metrics::describe_gauge!(
        "cloacina_ws_connections_active",
        "Currently open WebSocket connections by endpoint. `endpoint` is \
         bounded `{accumulator, reactor}`. RAII-guarded so a panic inside a \
         handler still decrements on Drop — defends against the leak shape \
         that motivated T-0534."
    );
    metrics::describe_counter!(
        "cloacina_ws_messages_total",
        "Total WebSocket messages by `endpoint` (`accumulator` | `reactor`) \
         and `direction` (`in` | `out`). Counts framed messages — ping/pong \
         heartbeats handled by axum are excluded."
    );
    metrics::describe_counter!(
        "cloacina_ws_auth_failures_total",
        "Total rejected WebSocket upgrade requests by bounded `reason`: \
         `ticket_expired`, `invalid_key`, `tenant_mismatch`, \
         `not_authorized`."
    );
    // Delivery substrate (COLLIERY-I-0114 / CLOACINA-T-0628). Backstop sweeper signals.
    metrics::describe_counter!(
        "cloacina_delivery_outbox_sweep_runs_total",
        "Total delivery-outbox sweep ticks. Sustained zero (with non-zero \
         outbox depth) means the sweeper is wedged; sustained high cadence is \
         expected and cheap (one scan per `sweep_interval`)."
    );
    metrics::describe_counter!(
        "cloacina_delivery_outbox_sweep_redeliveries_total",
        "Rows the sweeper reset from `delivered` back to `pending` because \
         their ack didn't arrive within `stuck_threshold` — i.e. rows the \
         relay had to retry via the backstop, not the normal NOTIFY path. \
         Sustained non-zero means recipients are disconnecting before \
         acking, or NOTIFY is being missed; chase via outbox-depth and the \
         WS connection metric."
    );
    metrics::describe_gauge!(
        "cloacina_delivery_outbox_open",
        "Current count of non-`acked` rows in `delivery_outbox` (sum of \
         `pending` + `delivered`). Sustained growth means delivery is wedged \
         — the analog of the compiler `sweep_resets_total` signal."
    );
    // CLOACINA-T-1024: the alert webhook counters.
    crate::alerts::describe_metrics();
    crate::actuator::builds::describe_metrics();
    crate::actuator::kubernetes::describe_metrics();
    crate::fleet_poll_dispatcher::describe_metrics();
    crate::autoscaler::step::describe_metrics();
    crate::tenants_file::reconcile::describe_metrics();
    // Execution-agent fleet (COLLIERY-I-0113 / CLOACINA-T-0634).
    metrics::describe_counter!(
        "cloacina_fleet_agents_evicted_total",
        "Agents removed by the fleet heartbeat sweeper after their heartbeat \
         went stale (older than 3× the advertised interval). Sustained \
         non-zero means agents are dying or losing connectivity."
    );
    metrics::describe_counter!(
        "cloacina_fleet_orphan_results_total",
        "Agent reports that no dispatch on any replica waited for: the report \
         of an older dispatch of a task, a second report, or a report whose \
         replica stopped (CLOACINA-T-1013, CLOACINA-T-1015). Counted when the \
         stored report is deleted by age, about 15 minutes after it came. The \
         report changes no state. Each one is work that ran and was not used; \
         sustained non-zero means tasks time out or agents are declared dead \
         while they still run."
    );
    metrics::describe_counter!(
        "cloacina_fleet_results_stored_for_replica_total",
        "Agent reports that reached a replica with no wait for them, and that \
         this replica stored in the result inbox for the replica that \
         dispatched the task (CLOACINA-T-1015, CLOACINA-T-1165). `tenant` is \
         the tenant of the agent that sent the report. A report that no \
         replica takes is also counted here, and later in \
         `cloacina_fleet_orphan_results_total`. Non-zero only with more than \
         one server replica."
    );
    metrics::describe_counter!(
        "cloacina_fleet_cancels_sent_total",
        "Cancel messages the server sent to an agent for a dispatch whose \
         result wait ended with no report (CLOACINA-T-1028). The agent kills \
         the task's worker process. Each one is an attempt that an agent did \
         not report in the task's time limit plus 30 seconds."
    );
    metrics::describe_counter!(
        "cloacina_fleet_late_report_waits_total",
        "Result waits that went on past the task's time limit plus 30 \
         seconds because the agent still held the packet: a finished result \
         it could not deliver yet, for example while the database was away \
         (CLOACINA-T-1251). The wait goes on for up to 15 minutes."
    );
    metrics::describe_counter!(
        "cloacina_fleet_undecodable_packets_total",
        "Work packets that their agent could not decode and reported with \
         POST /v1/agent/undecodable, by kind (CLOACINA-T-1058). Any value \
         above zero means a server and an agent of different versions."
    );
    metrics::describe_counter!(
        "cloacina_fleet_refused_undecodable_total",
        "POST /v1/agent/undecodable calls that named a delivery row not \
         addressed to the calling agent in its tenant (CLOACINA-T-1058). \
         Nothing changes."
    );
    metrics::describe_counter!(
        "cloacina_priority_held_total",
        "Runs that started at a lower priority than the one asked for, \
         because who asked may not set that priority, by tenant \
         (CLOACINA-T-1045)."
    );
    metrics::describe_counter!(
        "cloacina_reactor_predicate_errors_total",
        "Reactor subscription predicates that failed to evaluate, by \
         reactor. The subscription tries the firing again on the next tick."
    );
    metrics::describe_counter!(
        "cloacina_reactor_predicate_dead_letters_total",
        "Reactor firings given up after their subscription's predicate \
         failed 5 times in a row, by reactor. Each one started no workflow."
    );
    metrics::describe_counter!(
        "cloacina_scheduler_tasks_abandoned_total",
        "Tasks the stale-claim sweeper marked Failed with an ABANDONED: \
         error, because their claim went stale after the last recovery the \
         cap allows."
    );
    metrics::describe_counter!(
        "cloacina_python_import_interrupted_total",
        "Python package imports that hung and were interrupted: the load \
         failed and the interpreter stayed usable."
    );
    metrics::describe_gauge!(
        "cloacina_python_runtime_wedged",
        "1 when the embedded Python interpreter of the process is wedged (an \
         import that could not be interrupted holds it), else 0. While it is \
         1, restart the process."
    );
    metrics::describe_counter!(
        "cloacina_fleet_worker_starts_total",
        "Jobs (tasks and polls) that agents ran in a worker process, \
         from the agents' heartbeats (CLOACINA-T-1126): `start` is `cold` (a \
         new worker process, which loads the package) or `warm` (a worker \
         that ran a job of the same package version and tenant before and \
         kept the package loaded). Inline jobs are not counted. A low share \
         of `warm` means jobs pay the package load."
    );
    metrics::describe_counter!(
        "cloacina_fleet_warm_workers_retired_total",
        "Warm worker processes that agents ended, from the agents' heartbeats \
         (CLOACINA-T-1126), by `reason`: `idle`, `max_jobs`, `memory` (it \
         held more memory after a job than its agent allows), `dirty` (a \
         job changed the environment or left a process running), \
         `pool_full`, `pressure` (the agent was short of memory), `dead`, \
         `other`. A worker killed with its job (time limit, memory limit, \
         cancel) is not counted here."
    );
    metrics::describe_counter!(
        "cloacina_fleet_refused_results_total",
        "Agent reports for a dispatch this replica waits for that were refused \
         because of their sender (CLOACINA-T-1050): `reason` is `other_tenant` \
         (the agent is in another tenant than the dispatch) or `not_the_target` \
         (the packet is not addressed to that agent). The report changes no \
         state. An honest agent does not cause one."
    );
    metrics::describe_counter!(
        "cloacina_fleet_dispatches_taken_over_total",
        "Fleet dispatches whose server replica stopped, taken up by another \
         replica (CLOACINA-T-1084). `outcome`: `waiting` (the packet is open; \
         this replica waits for the report), `stored_report` (the report was \
         stored while no replica waited; this replica applies it), `lost` (no \
         report comes; the stale claim sweeper sends the task again)."
    );
    metrics::describe_counter!(
        "cloacina_delivery_refused_acks_total",
        "Acks on the delivery WebSocket for an outbox row that is not addressed \
         to the connection's own recipient and tenant (CLOACINA-T-1052). The \
         row is left as it is. One per re-targeted packet that an evicted \
         agent acks is normal; more means a client acks rows it was not sent."
    );
    metrics::describe_counter!(
        "cloacina_delivery_refused_subscriptions_total",
        "Delivery WebSocket upgrades refused because the key may not open the \
         recipient (CLOACINA-T-1051): `reason` is `unknown_agent`, \
         `other_tenant`, `other_key`, `no_owner`, `no_tenant` or \
         `unknown_recipient`."
    );
    metrics::describe_counter!(
        "cloacina_fleet_dispatch_deferred_total",
        "Fleet dispatch tries put back in the queue because no agent could \
         take the task: no live agent of its tenant had a free slot, or the \
         chosen agent was full (CLOACINA-T-1012). The task keeps its attempt \
         count and is tried again after 2 s. Sustained growth means a tenant \
         needs more agents."
    );
    metrics::describe_counter!(
        "cloacina_fleet_artifact_fetch_refusals_total",
        "Fleet dispatches that an agent refused because it could not fetch \
         the task's package artifact or source (CLOACINA-T-1064). The task \
         waits and is dispatched again with no use of a retry attempt, for \
         up to --fleet-artifact-fetch-wait-s per attempt; the refusal at or \
         past that limit fails the attempt and is counted too. Sustained \
         growth means agents cannot reach the server's artifact route, or a \
         package artifact is gone."
    );
    metrics::describe_counter!(
        "cloacina_fleet_secret_key_waits_total",
        "Fleet dispatches of a task that binds a secret, put back in the \
         queue because the chosen agent had no one-time secret key left \
         (CLOACINA-T-1172). The task keeps its attempt, waits with the reason \
         secret_keys and is tried again after 2 s; the agent's next heartbeat \
         refills its pool. Sustained growth means an agent does not post new \
         keys."
    );
    metrics::describe_counter!(
        "cloacina_fleet_work_reassigned_total",
        "In-flight delivery_outbox rows re-targeted from an evicted (dead) \
         agent to a live agent by the heartbeat sweeper's reclaim path \
         (CLOACI-T-0634). Tracks how much work crashed agents shed onto the \
         rest of the fleet."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_agent_sockets_unregistered",
        "Agent delivery sockets that this replica's last heartbeat-sweeper \
         tick found with no roster row, and closed (CLOACINA-T-1190). Such an \
         agent gets no work until it registers again; with its socket closed \
         it does. Non-zero after a database outage means the sweep evicted \
         agents that were alive."
    );
    metrics::describe_counter!(
        "cloacina_fleet_agent_sockets_closed_total",
        "Agent delivery sockets that this replica's heartbeat sweeper closed \
         because the agent had no roster row (CLOACINA-T-1245). The counter \
         of cloacina_fleet_agent_sockets_unregistered: a scrape between two \
         ticks still sees each close. Growth after a database outage means \
         the sweep evicted agents that were alive."
    );
    metrics::describe_counter!(
        "cloacina_reactor_persist_failures_total",
        "Total `persist_reactor_state` failures, broken down by branch. \
         `kind` ∈ `cache_serialize`, `dirty_serialize`, `seq_serialize`, \
         `save`. The reactor downgrades to `ReactorHealth::Degraded` after \
         5 consecutive failures (any kind) and recovers on the next success. \
         See CLOACI-I-0108 / T-0590."
    );
    metrics::describe_counter!(
        "cloacina_accumulator_persist_failures_total",
        "Total accumulator persist failures, broken down by call site. \
         `kind` ∈ `checkpoint` (polling-accumulator save), `boundary` \
         (persist_boundary), `batch_buffer` (batch accumulator buffer save). \
         Replaces the silent `let _ = persist_*` patterns flagged as OPS-15."
    );
    metrics::describe_counter!(
        "cloacina_accumulator_values_over_limit_total",
        "Values over the value limit of a reactor in the graph runner \
         (CLOACINA-T-1327), by `accumulator` and `at`: `socket` (an injected \
         event, dropped), `source` (an event of a stream source, dropped) or \
         `emit` (a value the accumulator gave, not sent to the reactor)."
    );
    metrics::describe_counter!(
        "cloacina_reactor_checkpoint_size_warnings_total",
        "Checkpoints of a reactor in the graph runner over the warning size \
         (CLOACINA-T-1327). They are sent and stored."
    );
    metrics::describe_counter!(
        "cloacina_reactor_checkpoints_over_max_total",
        "Checkpoints of a reactor in the graph runner over the maximum size \
         (CLOACINA-T-1327). They are not sent: the reactor runs on, shows as \
         degraded, and nothing after its last stored checkpoint is durable."
    );
    metrics::describe_counter!(
        "cloacina_reactor_metrics_left_out_total",
        "What the worker of a reactor on an agent, or its agent, did not keep \
         of the reactor's metrics for the server (CLOACINA-T-1367). `kind` ∈ \
         `observation` (a histogram observation over the most of one frame), \
         `series` (a record to a series over the most of one frame). Above \
         zero: the histograms of the reactor have fewer observations than \
         the worker made, or some of its series are short."
    );
    metrics::describe_counter!(
        "cloacina_reactor_metrics_refused_total",
        "Reactor metrics from an agent that the server did not record \
         (CLOACINA-T-1367). `reason` ∈ `not_owner` (a frame of an agent that \
         is not the owner of the reactor at that epoch; one after a reactor \
         moved is normal), `owner_not_read` (the database did not answer), \
         `invalid` (a frame that does not parse), `too_large` (a frame with \
         too many series or observations), `unknown_series` (one series that \
         the graph code does not record). An honest agent of this release \
         causes only `not_owner` and `owner_not_read`."
    );
    metrics::describe_counter!(
        "cloacina_context_size_warnings_total",
        "Total task contexts over the warning size (`--context-warn-bytes`, \
         default 1 MiB) and not over the hard limit, by tenant \
         (CLOACINA-T-1047). Counted for the context a task returns and for \
         the input context built for a task. Each one also writes a warn log \
         with the task, the size and the largest keys."
    );
    metrics::describe_histogram!(
        "cloacina_context_size_bytes",
        "Serialized size in bytes of a task context, by kind and tenant \
         (CLOACINA-T-1047). kind is `result` (the context a task returned, \
         measured where the result is written, for the in-process and the \
         fleet executor) or `input` (the context built for a task from its \
         dependencies, measured before the task runs or is sent to an \
         agent). A context over the hard limit is recorded too."
    );
    metrics::describe_counter!(
        "cloacina_context_merge_failures_total",
        "Total failures merging dependency contexts into a task's input \
         context. `kind` ∈ `parse` (dependency context JSON failed to \
         deserialize — fails the task as `ContextLoadFailed`), `merge` \
         (Context API rejected an insert/update — counted but does not \
         fail the task). Closes COR-11."
    );

    // Connect to Postgres with DB-backed registry (so uploaded packages get compiled + loaded)
    let mut runner_builder = DefaultRunnerConfig::builder();
    runner_builder = runner_builder.registry_storage_backend("database");
    // CLOACINA-T-1045: one server-wide ageing interval for waiting work.
    runner_builder = runner_builder.priority_aging_interval(priority_aging_interval());
    // CLOACINA-T-1047: one server-wide limit on the size of a task context.
    runner_builder = runner_builder
        .context_warn_bytes(context_limits.warn_bytes)
        .context_max_bytes(context_limits.max_bytes);
    if let Some(interval) = reconcile_interval {
        runner_builder = runner_builder.registry_reconcile_interval(interval);
    }
    // CLOACINA-T-0571, CLOACINA-T-1062: forward the verification config into
    // the runner so the reconciler's signature check at load fires even
    // when packages reach `workflow_packages` via paths other than the
    // upload route. This runner serves `public`: its packages, signature
    // rows and the trusted keys are in one database.
    runner_builder = runner_builder
        .require_signatures(require_signatures)
        .verification_org_id(verification_org_id.map(cloacina::UniversalUuid::from));
    // Default executor (CLOACINA-T-0640): every task dispatches to this one
    // executor key. `"default"` keeps all work on the in-process thread
    // executor; `"fleet"` sends it to the execution-agent fleet. Applied to BOTH
    // the global runner and every per-tenant runner — tenant workflows execute
    // on per-tenant runners (TenantRunnerCache, CLOACINA-T-0580), so the setting must
    // reach them too or fleet dispatch never fires for tenant tasks (the only
    // kind the server runs). The key is validated against the registered
    // executors after registration below.
    let default_executor = execution_mode.default_executor.clone();
    let package_load_mode = execution_mode.package_load_mode;
    let use_fleet = default_executor == "fleet";
    info!(default_executor = %default_executor, "Default executor configured");
    // CLOACINA-T-1075: where tenant code runs. Single trust is a warning: it
    // is a choice an operator must see in the log.
    if execution_mode.single_trust {
        warn!("{}", execution_mode.start_line());
    } else {
        info!("{}", execution_mode.start_line());
    }
    // CLOACINA-T-1317, CLOACINA-A-0024: a server that runs no tenant code in
    // its process runs its reactors on agents, in the graph runner. With
    // single trust they stay in the server process. The host is registered
    // before any runner is made: a reconciler takes it when it is made.
    let runner_mode =
        use_fleet && package_load_mode == cloacina::registry::PackageLoadMode::MetadataOnly;
    let late_reactor_host = runner_mode.then(|| {
        let host = Arc::new(crate::reactor_assigner::LateReactorHost::default());
        cloacina::computation_graph::reactor_host::register_reactor_host(host.clone());
        info!("reactive graphs run on agents, in the graph runner");
        host
    });
    runner_builder = runner_builder.default_executor(default_executor.clone());
    runner_builder = runner_builder.package_load_mode(package_load_mode);
    // CLOACINA-T-1081: an in-process task reads only the secrets its package
    // declares.
    runner_builder = runner_builder.secret_grants(cloacina::security::SecretGrantMode::Declared);
    let runner_config = runner_builder
        .build()
        .context("Invalid runner configuration")?;

    // Construct the database explicitly (rather than via `with_config`) so the
    // public tenant's secret resolver can be built against it and threaded onto
    // the runner's in-process executor (CLOACINA-T-0890): a locally-executed task
    // can then resolve `{"$secret": …}` bindings via `context.secret(...)`.
    // Without `CLOACINA_SECRET_KEK` the resolver is None and secret resolution
    // fails closed with a clear error.
    // CLOACINA-T-1080: the admin pool finds the global tables in
    // `cloacina_global` first, then `public`.
    // CLOACINA-T-1206: an unknown database URL is an error, not a panic.
    let admin_database = cloacina::Database::try_new_with_schema(
        &database_url,
        "cloacina",
        runner_config.db_pool_size(),
        None,
    )
    .and_then(|db| db.with_search_path_head(cloacina::database::GLOBAL_SCHEMA))
    .context("admin pool")?;
    // CLOACINA-T-1035: on a fresh install Postgres can come up after the
    // server. Wait for a connection, with backoff, before the migrations.
    // The HTTP listener binds later, so nothing answers `/ready` meanwhile.
    db_wait::wait_until_connected(
        database_wait_timeout,
        db_wait::Backoff::default(),
        || async {
            admin_database
                .get_postgres_connection()
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
    )
    .await
    .map_err(|e| {
        tracing::error!("{e}");
        anyhow::anyhow!(e)
    })?;
    // CLOACINA-T-1056: `public`, then each tenant schema. A tenant schema
    // that cannot be migrated stops the start.
    startup_migrations::migrate_at_start(&admin_database, startup_migrations::TenantSchemas::All)
        .await
        .map_err(|e| {
            tracing::error!("{e}");
            anyhow::anyhow!(e)
        })?;
    // CLOACINA-T-1080: the global tables move to `cloacina_global`, then
    // `public` gets its server role.
    startup_migrations::split_global_at_start(&admin_database)
        .await
        .map_err(|e| {
            tracing::error!("{e}");
            anyhow::anyhow!(e)
        })?;
    // CLOACINA-T-1071: rewrite stored secrets once in the form bound to their
    // tenant and name. Without a KEK no secret can be read, so there is
    // nothing to rewrite.
    match cloacina::security::SecretStoreResolver::kek_from_env() {
        Ok(kek) => {
            startup_migrations::bind_secrets_at_start(
                &admin_database,
                &database_url,
                startup_migrations::TenantSchemas::All,
                &kek,
            )
            .await
            .map_err(|e| {
                tracing::error!("{e}");
                anyhow::anyhow!(e)
            })?;
        }
        Err(e) => info!("stored secrets not checked for the bound form: {e}"),
    }
    // CLOACINA-T-1027: each runner's reconciler asks this check when it loads
    // a package: a task that names an agent pool the tenant does not have, or
    // requests more than one agent of its pool can hold, refuses the package.
    // Registered before the first runner is made, which takes it then.
    cloacina::registry::register_task_placement_check(Arc::new(
        placement_check::PoolPlacementCheck::new(admin_database.clone()),
    ));
    // CLOACINA-T-1081: each refused request for a secret writes an audit row.
    cloacina::security::register_secret_refusal_recorder(Arc::new(
        secrets::AuditSecretRefusalRecorder::new(admin_database.clone()),
    ));
    // CLOACINA-T-1080: `public`'s own pool, as a named tenant's: the admin
    // user, with `SET ROLE "public$server"` at each checkout. The global
    // runner runs on it; the admin pool stays for the global tables.
    // Its size is the global runner's pool size, as before the split.
    let public_database = cloacina::Database::try_new_with_schema(
        &database_url,
        "cloacina",
        runner_config.db_pool_size(),
        None,
    )
    .and_then(|db| db.with_search_path_head("public"))
    .and_then(|db| db.with_session_role(&cloacina::database::server_role_name("public")))
    .context("public pool")?;
    let public_secret_resolver = secrets::runner_secret_resolver("public", &public_database);
    let runner = DefaultRunner::with_database_secrets(
        public_database.clone(),
        // The trusted keys are global (CLOACINA-T-1062).
        runner_config.with_signature_trust_database(Some(admin_database.clone())),
        None,
        public_secret_resolver,
    )
    .await
    .context("Failed to connect to database")?;
    // CLOACINA-T-1045, CLOACINA-T-1123: a priority that a package of the
    // `public` tenant declares, or a schedule asks for, is held to the limit
    // of who published or created it, at each run start. The OIDC map is
    // read once here and shared with the routes. The watch of the tenants
    // file adds the rules of its members to it (CLOACINA-T-1521).
    let oidc_policy = Arc::new(crate::oidc::MappingPolicy::from_env());
    // CLOACINA-T-1080: keys, login sessions and accounts are global tables,
    // read through the admin pool; the runner's own pool is `public`'s.
    let priority_lookup = priority_authority::PrincipalLookup {
        admin: admin_database.clone(),
        oidc_policy: oidc_policy.clone(),
    };
    runner.set_priority_authority(Arc::new(priority_authority::PublisherLimit::with_lookup(
        "public",
        priority_lookup.clone(),
    )));

    info!("Connected to Postgres, migrations applied");

    // CLOACINA-T-1053: the server's registry requires a tenant on every
    // graph endpoint. The reconciler of each runner stamps its tenant
    // (`public` for the admin runner), so no graph loads with the allow-all
    // policy of embedded use, and a key reaches its own tenant's graphs only.
    let endpoint_registry = EndpointRegistry::requiring_tenants();
    // CLOACINA-T-1080: the admin DAL (global tables); the global runner's
    // own database is `public`'s pool.
    let unified_dal = cloacina::dal::unified::DAL::new(admin_database.clone());
    // CLOACINA-T-0862: the per-tenant schema-scoped `Database` cache, shared by
    // the routes (via AppState), the fleet secret resolver factory and the
    // graph scheduler: they must resolve the same tenant schemas.
    // CLOACINA-T-1080: `public` resolves to its own pool.
    let tenant_database_cache = Arc::new(
        TenantDatabaseCache::new(database_url.clone()).with_public(public_database.clone()),
    );
    // CLOACINA-T-1080: each tenant's reactive state, firings and recovery
    // events are in its own schema, through its own pool.
    let mut graph_scheduler_inner =
        ComputationGraphScheduler::with_dal(endpoint_registry.clone(), unified_dal.clone())
            .with_tenant_dals(Arc::new(ServerTenantDals::new(
                tenant_database_cache.clone(),
                admin_database.clone(),
            )))
            // CLOACINA-T-1380: a reactor that runs in this process (single
            // trust) has the same size limits as a reactor on an agent.
            .with_limits(crate::reactor_assigner::configured_limits());

    // CLOACINA-T-0851 / ADR CLOACINA-A-0012: install cross-replica reactor
    // ownership. Every server replica takes ONE dedicated pooled connection —
    // the "ownership session" — which carries all of this replica's reactor
    // advisory locks. Operators sizing the pool must account for that one
    // reserved connection per replica.
    //
    // Installed unconditionally on Postgres, not only when multi-replica:
    // with a single replica every claim simply succeeds locally and the
    // watchdog always confirms, so behaviour is unchanged. There is no reliable
    // way for a replica to know how many peers exist, and a coordination
    // mechanism that is only switched on when someone remembers to is one that
    // will be off during the incident.
    //
    // A failure here FAILS STARTUP rather than degrading quietly. Running the
    // reactive layer without coordination is precisely the split-brain this
    // exists to prevent, and it is invisible from the outside — a replica would
    // happily process a stream that another replica also owns. Refusing to
    // start is loud, recoverable, and honest about what is wrong.
    #[cfg(feature = "postgres")]
    {
        use cloacina::computation_graph::reactor_ownership::{OwnershipSession, PostgresOwnership};

        let session = OwnershipSession::connect(&admin_database)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "failed to establish the reactor-ownership session: {e}. This connection \
                     carries this replica's reactor advisory locks; without it the reactive \
                     layer cannot guarantee that only one replica runs a given reactor, so \
                     the server refuses to start rather than risk two replicas processing \
                     the same stream."
                )
            })?;
        // CLOACINA-A-0012 Amendment 3: publish this replica's address on every won
        // claim so injects landing on other replicas can be steered here.
        // CLOACINA_ADVERTISED_ADDRESS is injected by the Helm chart when
        // `reactorAffinity.enabled`; absent (compose, bare-metal, chart flag
        // off) publication is skipped and misses use the outbox fallback —
        // correct, just not hot.
        let ownership = match std::env::var("CLOACINA_ADVERTISED_ADDRESS") {
            Ok(addr) if !addr.is_empty() => {
                info!(address = %addr, "reactor owner-address publication enabled");
                PostgresOwnership::new(session).with_publication(
                    cloacina::computation_graph::reactor_ownership::AddressPublication {
                        dal: unified_dal.clone(),
                        advertised_address: addr,
                    },
                )
            }
            _ => {
                info!(
                    "no CLOACINA_ADVERTISED_ADDRESS; owner addresses will not be published \
                     (injects that miss fall back to the delivery outbox)"
                );
                PostgresOwnership::new(session)
            }
        };
        graph_scheduler_inner.set_ownership(Arc::new(ownership));
        info!("reactor ownership session established (one pooled connection reserved)");
    }

    let graph_scheduler = Arc::new(graph_scheduler_inner);

    // Substrate startup (COLLIERY-I-0114, tasks CLOACINA-T-0626/T-0627): construct the
    // WS delivery sink and the per-replica DeliveryRelay; spawn the relay's
    // event-driven drain loop and (on Postgres) the LISTEN task that forwards
    // NOTIFYs to the relay's wake handle. The `_substrate_shutdown_tx` is
    // held for the lifetime of `run()`; when it drops on shutdown, the spawned
    // tasks observe the receiver-side error and exit cleanly.
    let delivery_sink = Arc::new(crate::delivery_sink::WsDeliverySink::new());
    // CLOACINA-T-0851: reactive events addressed to accumulators are drained by
    // the same relay. Each replica's accumulator sink delivers only what it
    // actually hosts and answers NoRoute otherwise, so an event injected on any
    // replica reaches the one that owns the reactor without either sink needing
    // to know about the other.
    let accumulator_sink = Arc::new(
        cloacina::computation_graph::reactor_routing::AccumulatorDeliverySink::new(
            endpoint_registry.clone(),
        ),
    );
    let composite_sink = Arc::new(cloacina::delivery::CompositeDeliverySink::new(vec![
        delivery_sink.clone(),
        accumulator_sink,
    ]));
    let delivery_relay =
        cloacina::delivery::DeliveryRelay::new(unified_dal.clone(), composite_sink);
    let delivery_wake = delivery_relay.wake_handle();
    let (_substrate_shutdown_tx, substrate_shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(delivery_relay.run(substrate_shutdown_rx.clone()));
    #[cfg(feature = "postgres")]
    tokio::spawn(cloacina::delivery::run_pg_listener(
        database_url.clone(),
        "delivery_outbox".to_string(),
        delivery_wake.clone(),
        substrate_shutdown_rx.clone(),
    ));
    // Safety-net sweeper (CLOACINA-T-0628): periodic backstop for missed NOTIFYs,
    // disconnects, and replica crashes between commit and ack. Default
    // 30s/60s cadence/threshold; backend-agnostic.
    let delivery_sweeper =
        cloacina::delivery::DeliverySweeper::new(unified_dal.clone(), delivery_wake.clone());
    tokio::spawn(delivery_sweeper.run(substrate_shutdown_rx.clone()));

    // CLOACINA-T-0851 / CLOACINA-A-0012 Amendment 1: reactor-ownership watchdog.
    //
    // Advisory locks auto-release when a replica DIES, which handles failover.
    // They do not help when the ownership connection drops while the replica
    // keeps running: Postgres frees the locks, another replica claims the
    // reactor, and this one would carry on running it unaware. This loop
    // re-asserts what we believe we own and halts anything we have lost.
    //
    // Cadence: with the default tolerance of 3 consecutive unverifiable checks,
    // a total loss of database contact is acted on after roughly
    // REACTOR_OWNERSHIP_CHECK_INTERVAL * 3. Short enough to bound
    // double-processing, long enough that an ordinary blip does not stop
    // healthy reactors — a reactive workload that flaps on every transient
    // error is worse than one that takes ~15s to notice a real partition.
    if graph_scheduler.has_ownership_coordination() {
        let scheduler_for_watchdog = graph_scheduler.clone();
        let mut watchdog_shutdown = substrate_shutdown_rx.clone();
        tokio::spawn(async move {
            use cloacina::computation_graph::reactor_ownership::OwnershipWatchdog;
            let mut watchdog = OwnershipWatchdog::new(REACTOR_OWNERSHIP_INDETERMINATE_TOLERANCE);
            let mut ticker = tokio::time::interval(REACTOR_OWNERSHIP_CHECK_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let halted = scheduler_for_watchdog
                            .ownership_watchdog_tick(&mut watchdog)
                            .await;
                        if !halted.is_empty() {
                            warn!(
                                count = halted.len(),
                                "reactor-ownership watchdog halted reactors this replica no \
                                 longer owns"
                            );
                        }
                    }
                    _ = watchdog_shutdown.changed() => {
                        info!("reactor-ownership watchdog shutting down");
                        break;
                    }
                }
            }
        });
    }

    // Wire graph scheduler into the runner so the reconciler can route CG packages
    runner.set_graph_scheduler(graph_scheduler.clone()).await;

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
        if use_fleet {
            tokio::spawn(cloacina::delivery::run_pg_listener(
                database_url.clone(),
                crate::fleet_coordinator::RESULT_INBOX_CHANNEL.to_string(),
                result_inbox_wake,
                substrate_shutdown_rx.clone(),
            ));
        }
    }

    // CLOACINA-T-1024: alert webhook for finished runs. Off unless `main`
    // gave settings with `alerts::install`. The sender reads the notice rows
    // that the engine writes when a run ends, in each tenant schema.
    if let Some(alert_config) = crate::alerts::installed() {
        crate::alerts::spawn(
            alert_config.clone(),
            admin_database.clone(),
            tenant_database_cache.clone(),
            substrate_shutdown_rx.clone(),
        )
        .map_err(|e| anyhow::anyhow!(e))?;
    }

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
            runner_config_for_tenant_cache(
                reconcile_interval,
                &default_executor,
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
            let registrar: crate::tenant_runner_cache::FleetRegistrar =
                Arc::new(move |runner: &cloacina::DefaultRunner| {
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
                    // whose replica stopped. The loop ends with the executor.
                    let fleet_executor = Arc::new(fleet_executor);
                    fleet_executor.spawn_takeover_loop(reg_shutdown.clone());
                    if runner.register_executor("fleet", fleet_executor) {
                        info!("Fleet executor registered on per-tenant runner dispatcher");
                    } else {
                        warn!(
                            "per-tenant runner has no dispatcher — fleet routing will \
                             not fire for this tenant"
                        );
                    }
                });
            cache.with_fleet_registrar(registrar)
        } else {
            cache
        }
    };

    // CLOACINA-T-0789/0790: discover the OIDC issuer at startup if configured.
    // Discovery failure (e.g. issuer unreachable) disables OIDC login rather
    // than failing the whole server — API-key + local auth still work.
    let oidc_provider = match crate::oidc::OidcConfig::from_env() {
        Some(cfg) => match crate::oidc::OidcProvider::discover(cfg).await {
            Ok(p) => {
                info!("OIDC relying party configured and discovered");
                Some(p)
            }
            Err(e) => {
                warn!("OIDC configured but discovery failed ({e}); OIDC login disabled");
                None
            }
        },
        None => None,
    };
    // CLOACINA-T-1522: the connect page leaves out an `sso` tab when the
    // server has no OIDC sign-in. Say so at start.
    if oidc_provider.is_none()
        && crate::routes::login_methods::installed()
            .is_some_and(|m| m.contains(&cloacina_api_types::LoginMethod::Sso))
    {
        warn!(
            "--ui-login-methods lists sso, but the server has no OIDC sign-in; \
             the connect page does not show the SSO tab"
        );
    }
    // CLOACINA-T-0801: Postgres-backed login-flow state (multi-replica safe).
    let oidc_login = Arc::new(crate::oidc::LoginFlowStore::with_db(
        admin_database.clone(),
        std::time::Duration::from_secs(600),
    ));

    // CLOACINA-T-0808: platform-wide default agent-capacity limit. Per-tenant
    // exceptions live in `agent_capacity_limits`; this is the fallback. Default 4.
    let default_max_agents = std::env::var("CLOACINA_DEFAULT_MAX_AGENTS")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(4);

    // CLOACINA-T-0812: initial agent(s) auto-provisioned on tenant create. The
    // create-tenant handler clamps this to `default_max_agents` and writes the
    // result as the new tenant's `desired_count` (best-effort). Default 1; `0`
    // disables auto-provision.
    let initial_agents = std::env::var("CLOACINA_INITIAL_AGENTS")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);

    // CLOACINA-T-0810: build the fleet actuator, FAIL CLOSED (REQ-008). A
    // misconfigured/unsafe actuator must refuse to start the server — never
    // silently scale the wrong substrate. `CLOACINA_FLEET_ACTUATOR` selects it
    // (default `none` = actuation off); the substrate guard validates the choice
    // against the detected host (refuses Docker-on-Kubernetes, refuses with no
    // Docker socket).
    let actuator_kind = crate::actuator::guard::actuator_kind_from_env();
    // CLOACINA-T-1034: the settings of the per-tenant compilers. Off unless
    // CLOACINA_TENANT_COMPILERS is true. A value that cannot be used stops the
    // start, as a bad actuator does.
    let tenant_compilers = crate::actuator::compiler::CompilerSettings::from_env(&database_url)
        .map_err(|e| anyhow::anyhow!("FATAL: per-tenant compiler settings: {e}"))?;
    // CLOACINA-T-1411: the build cache `sccache` only with single trust.
    if let Some(settings) = &tenant_compilers {
        settings
            .check_trust(execution_mode.single_trust)
            .map_err(|e| anyhow::anyhow!("FATAL: per-tenant compiler settings: {e}"))?;
    }
    // CLOACINA-T-1485: the caps an upload is checked against. The settings
    // were checked already; an error here stops the start all the same.
    let build_policy = tenant_compilers
        .as_ref()
        .map(|s| s.build_policy())
        .transpose()
        .map_err(|e| anyhow::anyhow!("FATAL: per-tenant compiler settings: {e}"))?;
    // CLOACINA-T-1101: the log format of the agents the actuator starts. A
    // value that is not `text` or `json` stops the start, whatever the
    // actuator.
    let agent_log_format =
        crate::actuator::agent_log_format_from_env().map_err(|e| anyhow::anyhow!("FATAL: {e}"))?;
    // CLOACINA-T-1095: a key revoked on any server (a tenant delete) clears
    // the key cache of this one when the notice arrives. Made before the
    // actuator, which sends the notice when it revokes agent keys
    // (CLOACINA-T-1083).
    let key_cache = Arc::new(crate::routes::auth::KeyCache::default_cache());
    let key_notice: Arc<dyn crate::actuator::KeyRevocationNotice> = Arc::new(
        crate::routes::auth::DbKeyRevocationNotice::new(admin_database.clone(), key_cache.clone()),
    );
    let fleet_actuator = crate::actuator::guard::build_actuator(
        &actuator_kind,
        &crate::actuator::guard::HostSubstrate,
        admin_database.clone(),
        tenant_compilers,
        agent_log_format,
        Some(key_notice),
    )
    .map_err(|e| {
        anyhow::anyhow!(
            "FATAL: fleet actuator (CLOACINA_FLEET_ACTUATOR={actuator_kind}) refused to start \
             — {e}. Set CLOACINA_FLEET_ACTUATOR to a valid, safe value (none | docker | kubernetes) or fix \
             the substrate. The server will not start with a misconfigured actuator."
        )
    })?;
    // CLOACINA-T-1069: the actuator's start checks. With the Kubernetes
    // actuator and its agent NetworkPolicy on, a server that cannot write the
    // policy does not start.
    fleet_actuator.preflight().await.map_err(|e| {
        anyhow::anyhow!(
            "FATAL: fleet actuator (CLOACINA_FLEET_ACTUATOR={actuator_kind}) start check \
             failed — {e}"
        )
    })?;
    info!(
        actuator = %fleet_actuator.kind(),
        "fleet actuator initialized"
    );
    // CLOACINA-T-1075: with no single trust every task waits for an agent.
    // With no actuator only agents that register themselves can take it.
    if !execution_mode.single_trust && fleet_actuator.kind() == "none" {
        warn!(
            "no fleet actuator (CLOACINA_FLEET_ACTUATOR=none): packaged work waits for agents \
             that register themselves, for example from the cloacina-agent chart"
        );
    }
    // CLOACINA-T-1133: the Docker actuator is for one user only. With more
    // than one tenant (`public` and the tenant schemas) the start logs a
    // warning; the server still starts.
    if fleet_actuator.kind() == "docker" {
        match cloacina::database::DatabaseAdmin::new(admin_database.clone())
            .list_migrated_tenant_schemas()
            .await
        {
            Ok(schemas) => {
                if let Some(warning) = crate::actuator::guard::docker_single_user_warning(
                    fleet_actuator.kind(),
                    schemas.len() + 1,
                ) {
                    warn!("{warning}");
                }
            }
            Err(e) => warn!(
                error = %e,
                "the Docker fleet actuator is for one user only; the tenant count could not be read"
            ),
        }
    }

    #[cfg(feature = "postgres")]
    crate::routes::auth::spawn_key_revocation_listener(
        database_url.clone(),
        key_cache.clone(),
        substrate_shutdown_rx.clone(),
    );

    let state = AppState {
        database: admin_database.clone(),
        default_max_agents,
        initial_agents,
        runner: Arc::new(runner),
        key_cache,
        endpoint_registry,
        graph_scheduler: graph_scheduler.clone(),
        delivery_sink: delivery_sink.clone(),
        delivery_wake: delivery_wake.clone(),
        agent_registry: agent_registry.clone(),
        fleet_coordinator: fleet_coordinator.clone(),
        security_config: SecurityConfig {
            require_signatures,
            verification_org_id: verification_org_id.map(cloacina::UniversalUuid::from),
            ..SecurityConfig::default()
        },
        // CLOACINA-T-0916: DB-backed tickets — minted on any replica, redeemable
        // on any replica (single-use via atomic CAS). No session affinity.
        ws_tickets: Arc::new(crate::routes::auth::WsTicketStore::with_db(
            admin_database,
            std::time::Duration::from_secs(60),
        )),
        metrics_handle,
        tenant_databases: tenant_database_cache.clone(),
        // CLOACINA-T-0580: the per-tenant runners. The size is a warning limit
        // (CLOACINA-T-1031), 256 by default; zero is read as 1.
        tenant_runners: Arc::new(tenant_runner_cache),
        tenant_deletion_drain_timeout,
        // Clamp to >=1 so the advertised interval matches the sweeper's
        // clamped cadence (the agent also clamps, but keep server-side parity).
        agent_heartbeat_interval_seconds: agent_heartbeat_interval_s.max(1),
        authz_table: Arc::new(crate::routes::authz::build_authz_table()),
        oidc: oidc_provider,
        oidc_policy,
        oidc_login,
        ui_login_methods: crate::routes::login_methods::installed(),
        // CLOACINA-T-0923: local-login brute-force throttle (COLLIERY-I-0117 OQ-13).
        // Read once here; the counters themselves are DB rows, so a lockout is
        // enforced by every replica.
        login_throttle: crate::routes::local_auth::LoginThrottleConfig::from_env(),
        fleet_actuator: fleet_actuator.clone(),
        package_load_mode,
        build_policy,
    };

    // Bootstrap: create initial admin key if none exist
    bootstrap_admin_key(&state, &home, bootstrap_key.as_deref()).await?;

    // CLOACINA-T-0779: demo-only — seed deterministic tenant-SCOPED keys so the
    // demo can show tenant isolation (each key 403s the other tenant). Gated by
    // CLOACINA_DEMO_TENANT_KEYS; a no-op in normal deployments.
    bootstrap_demo_tenant_keys(&state).await?;

    // CLOACINA-T-1055: a key whose stored role is not one of the four holds
    // no permission. Name such keys at start, so an operator sees why a key
    // that worked before the upgrade is refused.
    warn_keys_with_unknown_role(&state).await;

    // Operational-metrics publisher (CLOACINA-T-0718): pushes server/compiler/
    // fleet/reconciler snapshots to a subscribed Operations UI over the WS
    // substrate (direct sink push, not the durable outbox). No-op when nothing
    // is subscribed.
    crate::ops_metrics::spawn(state.clone(), substrate_shutdown_rx.clone());

    // Retention (CLOACINA-T-1023): removes finished runs and acked outbox rows
    // past their periods, per schema, on one replica per tick.
    crate::retention::spawn(state.clone(), retention, substrate_shutdown_rx.clone());

    // Tenant runners (CLOACINA-T-1031): a runner for every tenant schema, at
    // start and then on a pass, so a tenant's schedules fire with no call for
    // that tenant. Each replica holds its own runners.
    crate::tenant_runner_cache::spawn(state.clone(), substrate_shutdown_rx.clone());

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
            info!("Fleet executor registered on dispatcher under key 'fleet'");
        } else {
            warn!(
                "Fleet executor NOT registered — runner has no dispatcher \
                 (push-based execution disabled); fleet dispatch will not fire"
            );
        }
    }

    // CLOACINA-T-0640: hard-match the configured default executor against the
    // registered executor keys. The thread runner always registers "default";
    // "fleet" is registered just above only when opted in. A typo'd key would
    // otherwise silently send ALL work to a nonexistent executor — every task
    // would dispatch-error and the server would look hung — so fail fast at boot
    // instead.
    if !state.runner.has_executor(&default_executor) {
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
    if fleet_actuator.kind() != "none" {
        let loop_actuator = fleet_actuator.clone();
        let loop_dal = unified_dal.clone();
        let loop_db = state.database.clone();
        let loop_registry = agent_registry.clone();
        // CLOACINA-T-1409: the build pass, with the build rows of each
        // tenant. One for the life of the loop: it removes the compilers of
        // an older server once.
        let loop_builds = crate::actuator::builds::BuildPass::new(std::sync::Arc::new(
            crate::actuator::builds::DalBuildRows::new(
                state.database.clone(),
                state.tenant_databases.clone(),
            ),
        ));
        let mut loop_shutdown = substrate_shutdown_rx.clone();
        // CLOACINA-T-1077, CLOACINA-A-0024: with packages loaded from their
        // metadata, a poll trigger and a reactor run on the tenant's agents,
        // so such a tenant keeps one.
        let loop_poll_floor =
            package_load_mode == cloacina::registry::PackageLoadMode::MetadataOnly;
        let loop_tenant_databases = state.tenant_databases.clone();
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
        let default_max = default_max_agents;
        let tick = scale_cfg.interval;
        // CLOACINA-T-1029: a task for a pool at zero agents goes through to
        // the wait, where the autoscaler sees it.
        crate::fleet_executor::set_autoscaled_agents(autoscale_enabled);
        info!(
            actuator = %fleet_actuator.kind(),
            interval_s = tick.as_secs(),
            autoscale_enabled,
            idle_s = scale_cfg.idle.as_secs(),
            cooldown_s = scale_cfg.cooldown.as_secs(),
            floor = scale_cfg.floor,
            "fleet control loop started (leader-gated)"
        );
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
                        crate::autoscaler::leader::with_fleet_leadership(&loop_db, || async {
                            // CLOACINA-T-1077, CLOACINA-A-0024: the tenants that
                            // keep one agent for their poll triggers and their
                            // reactors.
                            let poll_tenants: std::collections::HashSet<String> = if loop_poll_floor {
                                match crate::fleet_poll_dispatcher::tenants_with_polls(
                                    &loop_db,
                                    &loop_tenant_databases,
                                )
                                .await
                                {
                                    Ok(t) => t,
                                    Err(e) => {
                                        warn!(error = %e, "fleet: tenants with poll triggers or reactors could not be read; no poll floor this tick");
                                        std::collections::HashSet::new()
                                    }
                                }
                            } else {
                                std::collections::HashSet::new()
                            };
                            metrics::gauge!("cloacina_fleet_poll_floor_tenants").set(poll_tenants.len() as f64);

                            // (a) AUTOSCALE (CLOACINA-T-1029) — each pool of each
                            // tenant scales on its waiting work that does not fit,
                            // and goes back to its min when idle.
                            if autoscale_enabled {
                                // CLOACINA-T-0916: the DB-backed live roster — the
                                // WHOLE fleet, not this replica's slice.
                                match loop_registry.live_agents().await {
                                    Ok(live) => {
                                        crate::autoscaler::step::run(crate::autoscaler::step::StepInputs {
                                            admin: &loop_db,
                                            tenants: &loop_tenant_databases,
                                            live: &live,
                                            poll_tenants: &poll_tenants,
                                            default_max_agents: default_max,
                                            cfg: &scale_cfg,
                                            spare: &spare_timers,
                                        })
                                        .await;
                                    }
                                    Err(e) => warn!(error = %e, "fleet autoscale: roster read failed; skipping autoscale step"),
                                }
                            }

                            // (b) RECONCILE — drive actual→desired for each tenant.
                            let mut desired = match loop_dal.agent_desired().list_all().await {
                                Ok(rows) => rows,
                                Err(e) => {
                                    warn!(error = %e, "fleet reconcile: failed to read desired counts; skipping reconcile step");
                                    return;
                                }
                            };
                            // CLOACINA-T-1021: a tenant with stored agent pools is
                            // reconciled too, also with no desired count (0 agents
                            // in `default`): its other pools run their own counts.
                            match loop_dal.agent_pools().list_tenants().await {
                                Ok(pool_tenants) => {
                                    for tenant in pool_tenants {
                                        if !desired.iter().any(|(t, _)| *t == tenant) {
                                            desired.push((tenant, 0));
                                        }
                                    }
                                }
                                Err(e) => warn!(error = %e, "fleet reconcile: failed to read agent pool tenants"),
                            }
                            // CLOACINA-T-1077: one agent at least for a tenant
                            // with a poll trigger, also with no desired count.
                            let desired = crate::fleet_poll_dispatcher::apply_poll_floor(desired, &poll_tenants);
                            for (tenant, want) in desired {
                                match loop_actuator.reconcile(&tenant, want).await {
                                    Ok(out) if out.spawned > 0 || out.stopped > 0 => {
                                        info!(
                                            tenant = %tenant,
                                            desired = want,
                                            spawned = out.spawned,
                                            stopped = out.stopped,
                                            running = out.running,
                                            "fleet reconcile: actuated tenant"
                                        );
                                    }
                                    Ok(_) => {}
                                    Err(e) => warn!(
                                        tenant = %tenant,
                                        desired = want,
                                        error = %e,
                                        "fleet reconcile: tenant reconcile failed"
                                    ),
                                }
                            }

                            // (c) BUILDS (CLOACINA-T-1409) — end the builds
                            // that ended, and start a build for each pending
                            // row under the caps. After the agents, so their
                            // namespace and policy exist.
                            loop_builds.run(loop_actuator.as_ref()).await;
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

    // CLOACINA-T-1515: the tenants file. After the migrations and before
    // the server listens: the server reads the file once, applies it if it
    // is valid, and then reads it on each poll. A file that cannot be read
    // stops the start; a file that is not valid does not.
    if let Some(config) = crate::tenants_file::watch::configured() {
        crate::tenants_file::watch::start(
            state.clone(),
            config.clone(),
            substrate_shutdown_rx.clone(),
        )
        .await?;
    }

    // Keep references for shutdown
    let scheduler_for_shutdown = state.graph_scheduler.clone();
    let runner_for_shutdown = state.runner.clone();
    let tenant_runners_for_shutdown = state.tenant_runners.clone();

    // Build router; CORS (when enabled) wraps everything, including
    // preflight OPTIONS for the /v1 nest.
    let metrics_handle_for_listener = state.metrics_handle.clone();
    let app = build_router_with(state, metrics_bind.is_none());
    let app = match cors_layer {
        Some(layer) => {
            info!("CORS enabled for origins: {:?}", cors.allowed_origins);
            app.layer(layer)
        }
        None => app,
    };

    // Start server with graceful shutdown
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("Failed to bind to {}", bind))?;
    // CLOACINA-T-1025: the metrics listener binds before the server reports
    // itself running, so a bad `--metrics-bind` fails start-up.
    let metrics_listener = match metrics_bind {
        Some(addr) => Some(
            tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("Failed to bind the metrics listener to {}", addr))?,
        ),
        None => None,
    };

    info!("");
    info!("API server is running on http://{}", bind);
    info!("  GET  /health     — liveness check");
    info!("  GET  /ready      — readiness check");
    match metrics_bind {
        Some(addr) => info!(
            "  GET  /metrics    — Prometheus metrics, only on http://{}",
            addr
        ),
        None => info!("  GET  /metrics    — Prometheus metrics"),
    }
    info!("  POST /v1/auth/keys      — create API key (auth required)");
    info!("  GET  /v1/auth/keys      — list API keys (auth required)");
    info!("  DEL  /v1/auth/keys/:id  — revoke key (auth required)");
    info!("");

    // Shared shutdown signal — used by supervision loop and graceful shutdown.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    // Supervision loop — auto-restart crashed accumulator/reactor tasks. The
    // runner started it in `set_graph_scheduler` (CLOACINA-T-1227); this call
    // does nothing while it runs. `shutdown_all` stops it.
    scheduler_for_shutdown
        .ensure_supervision(cloacina::computation_graph::scheduler::SUPERVISION_INTERVAL);

    if let Some(listener) = metrics_listener {
        let mut rx = shutdown_rx.clone();
        let router = metrics_router(metrics_handle_for_listener);
        tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = rx.changed().await;
                })
                .await;
            if let Err(e) = served {
                warn!("metrics listener exited with error: {}", e);
            }
        });
    }

    let scheduler_handle = {
        let scheduler = scheduler_for_shutdown.clone();
        let mut rx = shutdown_rx; // move, not clone — only consumer
        tokio::spawn(async move {
            let _ = rx.changed().await;
            info!("Shutting down graph scheduler...");
            scheduler.shutdown_all().await;
            info!("Computation graph scheduler shutdown complete");
        })
    };

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        // Signal the graph scheduler to shut down first
        let _ = shutdown_tx.send(true);
        // Wait for graph scheduler to finish flushing/persisting
        let _ = scheduler_handle.await;
        // Shut down the workflow runner (scheduler loop, executor, stale claim sweeper)
        info!("Shutting down workflow runner...");
        match tokio::time::timeout(
            std::time::Duration::from_secs(30),
            runner_for_shutdown.shutdown(),
        )
        .await
        {
            Ok(Ok(())) => info!("Workflow runner shutdown complete"),
            Ok(Err(e)) => warn!("Workflow runner shutdown error: {}", e),
            Err(_) => warn!("Workflow runner shutdown timed out after 30s"),
        }
        // CLOACINA-T-0580: shut down every cached per-tenant runner.
        info!("Shutting down tenant runner cache...");
        let results = tenant_runners_for_shutdown.shutdown_all().await;
        let total = results.len();
        let failed = results.values().filter(|r| r.is_err()).count();
        if failed == 0 {
            info!(
                tenant_runners = total,
                "Tenant runner cache shutdown complete"
            );
        } else {
            warn!(
                tenant_runners = total,
                failed, "Tenant runner cache shutdown completed with errors"
            );
            for (tenant, result) in results {
                if let Err(e) = result {
                    warn!(tenant_id = %tenant, error = %e, "tenant runner shutdown failed");
                }
            }
        }
    })
    .await
    .context("Server error")?;

    info!("API server shutdown complete");
    Ok(())
}

/// Middleware that makes a UUID request ID and a tracing span, and adds the
/// X-Request-Id header to the response.
async fn request_id_middleware(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let id = uuid::Uuid::new_v4().to_string();

    // CLOACINA-T-0578: pre-declare auth-derived fields as Empty so the auth
    // middleware can `record(...)` them onto this span after extraction.
    // `tracing::field::Empty` reserves the field; a recording call later
    // attaches the actual value, and the JSON/OTLP subscriber renders it
    // in every event nested under this span (handler logs, audit emits).
    let span = tracing::info_span!(
        "request",
        request_id = %id,
        method = %request.method(),
        path = %request.uri().path(),
        tenant_id = tracing::field::Empty,
        key_id = tracing::field::Empty,
        role = tracing::field::Empty,
    );
    let mut response = {
        use tracing::Instrument;
        next.run(request).instrument(span).await
    };
    if let Ok(val) = id.parse() {
        response.headers_mut().insert("x-request-id", val);
    }
    response
}

/// COLLIERY-I-0129 (CLOACINA-T-0847): the embedded Leptos UI. This binary serves it
/// with the `embedded-ui` feature. The engine, the REST API and the server
/// have one origin. There is no Nginx container and no CORS for the built-in
/// UI.
#[cfg(feature = "embedded-ui")]
mod embedded_ui {
    use axum::http::{StatusCode, Uri, header};

    /// The content type of a file of the embedded UI, from its extension. This
    /// code replaces `mime_guess` (CLOACINA-T-0942). Trunk writes a small, known set of
    /// asset types. An unknown extension gets the same fallback as
    /// `first_or_octet_stream` gave.
    fn asset_content_type(path: &str) -> &'static str {
        match path.rsplit('.').next() {
            Some("html") => "text/html",
            Some("js") | Some("mjs") => "text/javascript",
            Some("wasm") => "application/wasm",
            Some("css") => "text/css",
            Some("json") => "application/json",
            Some("png") => "image/png",
            Some("svg") => "image/svg+xml",
            Some("ico") => "image/x-icon",
            Some("txt") => "text/plain",
            Some("woff2") => "font/woff2",
            _ => "application/octet-stream",
        }
    }
    use axum::response::{IntoResponse, Response};

    #[derive(rust_embed::RustEmbed)]
    #[folder = "../../ui/dist"]
    pub(crate) struct UiAssets;

    /// Path prefixes that must NEVER go to the SPA. An unknown API path keeps
    /// its JSON 404 shape.
    const API_PREFIXES: &[&str] = &["/v1", "/health", "/ready", "/metrics", "/openapi.json"];

    pub(crate) async fn ui_fallback(uri: Uri) -> Response {
        let path = uri.path();
        if API_PREFIXES.iter().any(|p| path.starts_with(p)) {
            return super::fallback_404().await.into_response();
        }

        let asset_path = path.trim_start_matches('/');
        // Exact asset hit (hashed /assets/* etc.) → long-lived immutable cache.
        if !asset_path.is_empty()
            && asset_path != "index.html"
            && let Some(file) = UiAssets::get(asset_path)
        {
            let mime = asset_content_type(asset_path);
            return (
                [
                    (header::CONTENT_TYPE, mime.to_string()),
                    (
                        header::CACHE_CONTROL,
                        "public, max-age=31536000, immutable".to_string(),
                    ),
                ],
                file.data,
            )
                .into_response();
        }

        // SPA fallback: any other (client-routed) path serves index.html,
        // never cached so deploys take effect immediately.
        match UiAssets::get("index.html") {
            Some(index) => (
                [
                    (header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()),
                    (header::CACHE_CONTROL, "no-store".to_string()),
                ],
                index.data,
            )
                .into_response(),
            None => (
                StatusCode::NOT_FOUND,
                "embedded UI bundle missing index.html",
            )
                .into_response(),
        }
    }
}

#[cfg(all(test, feature = "embedded-ui"))]
mod embedded_ui_tests {
    use axum::http::{StatusCode, Uri, header};
    use axum::response::IntoResponse;

    /// COLLIERY-I-0129 (CLOACINA-T-0850): the three contracts of the fallback. An SPA path
    /// serves index.html (no-store). A real asset is immutable. An API prefix
    /// keeps the JSON 404 (never the SPA).
    #[tokio::test]
    async fn ui_fallback_contracts() {
        // Deep client route → index.html, no-store.
        let resp = super::embedded_ui::ui_fallback(Uri::from_static("/executions/abc"))
            .await
            .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );

        // Root → index.html too.
        let resp = super::embedded_ui::ui_fallback(Uri::from_static("/"))
            .await
            .into_response();
        assert_eq!(resp.status(), StatusCode::OK);

        // Unknown API path → JSON 404, NOT the SPA.
        let resp = super::embedded_ui::ui_fallback(Uri::from_static("/v1/nope"))
            .await
            .into_response();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .map(|v| v.to_str().unwrap_or("").contains("json"))
                .unwrap_or(false)
        );

        // A real hashed asset → immutable cache. Find one from the bundle.
        let asset = <super::embedded_ui::UiAssets as rust_embed::RustEmbed>::iter()
            .find(|p| p.starts_with("assets/"))
            .expect("bundle has hashed assets");
        let uri: Uri = format!("/{}", asset).parse().unwrap();
        let resp = super::embedded_ui::ui_fallback(uri).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
    }
}

/// The main router with `/metrics` on it. This is the behaviour when the
/// operator gives no `--metrics-bind`.
#[cfg(test)]
fn build_router(state: AppState) -> Router {
    build_router_with(state, true)
}

/// The router of the metrics listener (`--metrics-bind`, CLOACINA-T-1025):
/// `/metrics` and nothing else. It needs no `AppState`, so no route here can
/// reach the database or a tenant.
fn metrics_router(handle: metrics_exporter_prometheus::PrometheusHandle) -> Router {
    Router::new()
        .route(
            "/metrics",
            get(move || {
                let handle = handle.clone();
                async move { render_metrics(&handle) }
            }),
        )
        .fallback(fallback_404)
}

/// Every route of the server. Each one goes through [`RouteSet`], so the
/// start check can compare them with the authorization table
/// (CLOACINA-T-1055). The first set is the top level (no key). The second set
/// is the `/v1` nest.
///
/// `serve_metrics` is false when a separate metrics listener is on. Then
/// `/metrics` answers 404 here. It is an explicit route, so the embedded UI
/// fallback never answers for it.
///
/// Register a route here, and give it a row in
/// `routes::authz::build_authz_table`. With no row, the server does not start.
fn registered_routes(
    serve_metrics: bool,
) -> (
    crate::routes::authz::RouteSet,
    crate::routes::authz::RouteSet,
) {
    use crate::routes::authz::RouteSet;

    let v1 = RouteSet::new("/v1")
        // Key management
        .post("/auth/keys", crate::routes::keys::create_key)
        .get("/auth/keys", crate::routes::keys::list_keys)
        .delete("/auth/keys/{key_id}", crate::routes::keys::revoke_key)
        // WebSocket ticket exchange (single-use, short-lived)
        .post("/auth/ws-ticket", crate::routes::keys::create_ws_ticket)
        // CLOACINA-T-0794: login-session lifecycle (authenticated — caller's own key).
        .post("/auth/refresh", crate::routes::session::refresh)
        .post("/auth/logout", crate::routes::session::logout)
        // CLOACINA-T-0803: the caller's own role, so the UI can gate write/admin controls.
        .get("/auth/whoami", crate::routes::session::whoami)
        // Execution-agent fleet roster (admin, operator-facing) — COLLIERY-I-0123
        .get("/agents", crate::routes::agent::list_agents)
        // Compiler / build-pipeline status (admin) — COLLIERY-I-0123
        .get("/compiler/status", crate::routes::compiler::compiler_status)
        // CLOACINA-T-1085: the packages of every tenant that need a new
        // publish after a plugin interface change (platform admin).
        .get(
            "/packages/needs-new-build",
            crate::routes::workflows::list_packages_needing_new_build,
        )
        // Audit record (CLOACINA-T-1024): the platform form and the tenant form.
        .get("/audit", crate::routes::audit::list_audit)
        .get(
            "/tenants/{tenant_id}/audit",
            crate::routes::audit::list_tenant_audit,
        )
        // Tenant management
        .post("/tenants", crate::routes::tenants::create_tenant)
        .get("/tenants", crate::routes::tenants::list_tenants)
        // CLOACINA-T-1515: the state of the tenants file (platform admin).
        .get(
            "/tenants-file",
            crate::routes::tenants_file::get_tenants_file,
        )
        .delete(
            "/tenants/{schema_name}",
            crate::routes::tenants::remove_tenant,
        )
        // Tenant-scoped key creation (admin-only)
        .post(
            "/tenants/{tenant_id}/keys",
            crate::routes::keys::create_tenant_key,
        )
        // CLOACINA-T-0784: tenant-admin key self-service (list + revoke own-tenant).
        .get(
            "/tenants/{tenant_id}/keys",
            crate::routes::keys::list_tenant_keys,
        )
        .delete(
            "/tenants/{tenant_id}/keys/{key_id}",
            crate::routes::keys::revoke_tenant_key,
        )
        // CLOACINA-T-1123: the highest priority a key may set.
        .patch(
            "/tenants/{tenant_id}/keys/{key_id}",
            crate::routes::keys::update_tenant_key,
        )
        // CLOACINA-T-0797: tenant-admin local-account management.
        .post(
            "/tenants/{tenant_id}/accounts",
            crate::routes::local_auth::create_account,
        )
        .get(
            "/tenants/{tenant_id}/accounts",
            crate::routes::local_auth::list_accounts,
        )
        .delete(
            "/tenants/{tenant_id}/accounts/{account_id}",
            crate::routes::local_auth::disable_account,
        )
        .post(
            "/tenants/{tenant_id}/accounts/{account_id}/password",
            crate::routes::local_auth::reset_password,
        )
        // CLOACINA-T-1061: the trusted keys of package signing, per tenant.
        .post(
            "/tenants/{tenant_id}/trusted-keys",
            crate::routes::trusted_keys::add_trusted_key,
        )
        .get(
            "/tenants/{tenant_id}/trusted-keys",
            crate::routes::trusted_keys::list_trusted_keys,
        )
        .delete(
            "/tenants/{tenant_id}/trusted-keys/{key_id}",
            crate::routes::trusted_keys::revoke_trusted_key,
        )
        // CLOACINA-T-1372: the settings of a tenant.
        .get(
            "/tenants/{tenant_id}/settings",
            crate::routes::tenant_settings::get_tenant_settings,
        )
        .patch(
            "/tenants/{tenant_id}/settings",
            crate::routes::tenant_settings::update_tenant_settings,
        )
        // CLOACINA-T-1483: the package sources of a tenant.
        .get(
            "/tenants/{tenant_id}/package-sources",
            crate::routes::package_sources::list_package_sources,
        )
        .put(
            "/tenants/{tenant_id}/package-sources/{name}",
            crate::routes::package_sources::set_package_source,
        )
        .delete(
            "/tenants/{tenant_id}/package-sources/{name}",
            crate::routes::package_sources::delete_package_source,
        )
        // CLOACINA-T-0862: tenant secrets CRUD (metadata-only reads). Values are
        // write-only (create/rotate body); list/get never return a value.
        .post(
            "/tenants/{tenant_id}/secrets",
            crate::routes::secrets::create_secret,
        )
        .get(
            "/tenants/{tenant_id}/secrets",
            crate::routes::secrets::list_secrets,
        )
        .get(
            "/tenants/{tenant_id}/secrets/{name}",
            crate::routes::secrets::get_secret,
        )
        .put(
            "/tenants/{tenant_id}/secrets/{name}",
            crate::routes::secrets::rotate_secret,
        )
        .delete(
            "/tenants/{tenant_id}/secrets/{name}",
            crate::routes::secrets::delete_secret,
        )
        // CLOACINA-T-0808: agent-capacity limits (admin default + per-tenant exceptions).
        .post(
            "/tenants/{tenant_id}/limits",
            crate::routes::limits::set_tenant_limit,
        )
        .get(
            "/tenants/{tenant_id}/limits",
            crate::routes::limits::get_tenant_limit,
        )
        .delete(
            "/tenants/{tenant_id}/limits",
            crate::routes::limits::clear_tenant_limit,
        )
        // CLOACINA-T-1021: agent pools (settings and size of each pool of a tenant).
        .get(
            "/tenants/{tenant_id}/pools",
            crate::routes::pools::list_pools,
        )
        .get(
            "/tenants/{tenant_id}/pools/{pool}",
            crate::routes::pools::get_pool,
        )
        .put(
            "/tenants/{tenant_id}/pools/{pool}",
            crate::routes::pools::put_pool,
        )
        .delete(
            "/tenants/{tenant_id}/pools/{pool}",
            crate::routes::pools::delete_pool,
        )
        // CLOACINA-T-0809: per-tenant fleet scaling (desired-count provisioning).
        .get(
            "/tenants/{tenant_id}/fleet",
            crate::routes::fleet::get_fleet,
        )
        .post(
            "/tenants/{tenant_id}/fleet/provision",
            crate::routes::fleet::provision,
        )
        .post(
            "/tenants/{tenant_id}/fleet/deprovision",
            crate::routes::fleet::deprovision,
        )
        // Workflow packages (tenant-scoped)
        .post(
            "/tenants/{tenant_id}/workflows",
            crate::routes::workflows::upload_workflow,
        )
        .get(
            "/tenants/{tenant_id}/workflows",
            crate::routes::workflows::list_workflows,
        )
        .get(
            "/tenants/{tenant_id}/workflows/{name}",
            crate::routes::workflows::get_workflow,
        )
        .get(
            "/tenants/{tenant_id}/workflows/{name}/source",
            crate::routes::workflows::get_workflow_source,
        )
        // Pause / resume a workflow (block new executions) — CLOACINA-T-0749.
        .post(
            "/tenants/{tenant_id}/workflows/{name}/pause",
            crate::routes::workflows::pause_workflow,
        )
        .post(
            "/tenants/{tenant_id}/workflows/{name}/resume",
            crate::routes::workflows::resume_workflow,
        )
        // Versions of a package: list, and make an earlier one active
        // (CLOACINA-T-1018). The static `versions` segment wins over the
        // `{version}` wildcard of the delete route below.
        .get(
            "/tenants/{tenant_id}/workflows/{name}/versions",
            crate::routes::workflows::list_workflow_versions,
        )
        .post(
            "/tenants/{tenant_id}/workflows/{name}/versions/{version}/activate",
            crate::routes::workflows::activate_workflow_version,
        )
        // Named workflow instances (CLOACINA-T-0894). Declared BEFORE the
        // `{version}` delete so the static `instances` segment is never
        // shadowed by the version wildcard.
        .post(
            "/tenants/{tenant_id}/workflows/{name}/instances",
            crate::routes::instances::create_instance,
        )
        .get(
            "/tenants/{tenant_id}/workflows/{name}/instances",
            crate::routes::instances::list_instances,
        )
        .get(
            "/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
            crate::routes::instances::get_instance,
        )
        .delete(
            "/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
            crate::routes::instances::delete_instance,
        )
        // Backfills (CLOACINA-T-1020). The static `backfills` segment wins
        // over the `{version}` wildcard of the delete route below.
        .post(
            "/tenants/{tenant_id}/workflows/{name}/backfills",
            crate::routes::backfills::create_backfill,
        )
        .get(
            "/tenants/{tenant_id}/workflows/{name}/backfills",
            crate::routes::backfills::list_backfills,
        )
        .get(
            "/tenants/{tenant_id}/workflows/{name}/backfills/{id}",
            crate::routes::backfills::get_backfill,
        )
        .post(
            "/tenants/{tenant_id}/workflows/{name}/backfills/{id}/cancel",
            crate::routes::backfills::cancel_backfill,
        )
        .post(
            "/tenants/{tenant_id}/workflows/{name}/backfills/{id}/retry",
            crate::routes::backfills::retry_backfill,
        )
        .delete(
            "/tenants/{tenant_id}/workflows/{name}/{version}",
            crate::routes::workflows::delete_workflow,
        )
        // Trigger schedules (tenant-scoped, read-only)
        .get(
            "/tenants/{tenant_id}/triggers",
            crate::routes::triggers::list_triggers,
        )
        .get(
            "/tenants/{tenant_id}/triggers/{name}",
            crate::routes::triggers::get_trigger,
        )
        // Pause / resume a schedule (cron or trigger) — CLOACINA-T-0749.
        .post(
            "/tenants/{tenant_id}/triggers/{name}/pause",
            crate::routes::triggers::pause_trigger,
        )
        .post(
            "/tenants/{tenant_id}/triggers/{name}/resume",
            crate::routes::triggers::resume_trigger,
        )
        .post(
            "/tenants/{tenant_id}/triggers/{name}/fire",
            crate::routes::triggers::fire_trigger,
        )
        .get(
            "/tenants/{tenant_id}/triggers/{name}/interface",
            crate::routes::triggers::get_trigger_interface,
        )
        // Executions (tenant-scoped)
        .post(
            "/tenants/{tenant_id}/workflows/{name}/execute",
            crate::routes::executions::execute_workflow,
        )
        .get(
            "/tenants/{tenant_id}/executions",
            crate::routes::executions::list_executions,
        )
        .get(
            "/tenants/{tenant_id}/executions/{exec_id}",
            crate::routes::executions::get_execution,
        )
        // CLOACINA-T-1166: cancel a run.
        .post(
            "/tenants/{tenant_id}/executions/{exec_id}/cancel",
            crate::routes::executions::cancel_execution,
        )
        .get(
            "/tenants/{tenant_id}/executions/{exec_id}/events",
            crate::routes::executions::get_execution_events,
        )
        .get(
            "/tenants/{tenant_id}/executions/{exec_id}/tasks",
            crate::routes::executions::get_execution_tasks,
        )
        // CLOACINA-T-1091: the end of each attempt's output.
        .get(
            "/tenants/{tenant_id}/executions/{exec_id}/tasks/{task_id}/output",
            crate::routes::executions::get_task_output,
        )
        // CLOACINA-T-1507: the context values of a run.
        .get(
            "/tenants/{tenant_id}/executions/{exec_id}/context",
            crate::routes::execution_context::get_execution_context,
        )
        // Computation graph health routes. Paths are relative to the `/v1`
        // nest (CLOACINA-T-0595 / API-08).
        .get(
            "/health/accumulators",
            crate::routes::health_graphs::list_accumulators,
        )
        .get(
            "/health/reactors",
            crate::routes::health_graphs::list_reactors,
        )
        // Operator manual reactor fire (CLOACINA-T-0751) — REST surface over the
        // existing reactor ForceFire/FireWith mechanics. The tenant policy of
        // the endpoint is checked in the handler.
        .post(
            "/health/reactors/{name}/fire",
            crate::routes::health_graphs::fire_reactor,
        )
        // Observable fires (CLOACINA-T-0766): recent fires + per-minute cadence.
        .get(
            "/health/reactors/{name}/fires",
            crate::routes::health_graphs::list_reactor_fires,
        )
        .get(
            "/health/reactors/{name}/fires/timeseries",
            crate::routes::health_graphs::reactor_fire_timeseries,
        )
        // Operator manual accumulator inject (CLOACINA-T-0753) — REST analogue of
        // the WS accumulator-push path; typed JSON event, server-side encoding.
        .post(
            "/health/accumulators/{name}/inject",
            crate::routes::health_graphs::inject_accumulator,
        )
        // Declared input-interface discovery (COLLIERY-I-0127 / CLOACINA-T-0758) — the typed
        // slots an operator supplies to fire/inject; backs UI typed forms.
        .get(
            "/health/reactors/{name}/interface",
            crate::routes::health_graphs::get_reactor_interface,
        )
        .get(
            "/health/accumulators/{name}/interface",
            crate::routes::health_graphs::get_accumulator_interface,
        )
        .get("/health/graphs", crate::routes::health_graphs::list_graphs)
        .get(
            "/health/graphs/{name}",
            crate::routes::health_graphs::get_graph,
        )
        // WebSocket routes. The upgrade request goes through the middleware
        // like a REST route (bearer key, or a single-use ticket).
        .get("/ws/accumulator/{name}", crate::routes::ws::accumulator_ws)
        .get("/ws/reactor/{name}", crate::routes::ws::reactor_ws)
        // Substrate delivery (COLLIERY-I-0114 / CLOACINA-T-0627). The tenant comes from
        // the authenticated key and is enforced against
        // delivery_outbox.tenant_id.
        .get(
            "/ws/delivery/{recipient}",
            crate::routes::delivery_ws::delivery_ws,
        )
        // Execution-agent fleet (COLLIERY-I-0113 / CLOACINA-T-0631): a key of role
        // `agent` only. Register/heartbeat persist to the DB-backed roster
        // (CLOACINA-T-0916); result rendezvouses with the FleetExecutor (CLOACINA-T-0633).
        .post("/agent/register", crate::routes::agent::register_agent)
        .post("/agent/heartbeat", crate::routes::agent::heartbeat_agent)
        .post("/agent/keys", crate::routes::agent::replenish_keys)
        .post("/agent/result", crate::routes::agent::report_result)
        .post(
            "/agent/undecodable",
            crate::routes::agent::report_undecodable,
        )
        .get(
            "/agent/artifact/{digest}",
            crate::routes::agent::fetch_artifact,
        )
        .get("/agent/source/{digest}", crate::routes::agent::fetch_source)
        .get(
            "/agent/python-vendor/{digest}",
            crate::routes::agent::fetch_python_vendor,
        )
        .get(
            "/agent/providers/{digest}",
            crate::routes::agent::fetch_providers,
        )
        // The login routes: the caller has no key yet. Their rows are public.
        .post("/auth/local/login", crate::routes::local_auth::local_login)
        .get("/auth/oidc/login", crate::routes::oidc_auth::oidc_login)
        .get("/auth/methods", crate::routes::login_methods::auth_methods)
        .get("/auth/callback", crate::routes::oidc_auth::oidc_callback);

    // No key: liveness, metrics, the API document.
    let top = RouteSet::new("")
        .get("/health", health)
        .get("/ready", ready)
        .add(
            axum::http::Method::GET,
            "/metrics",
            if serve_metrics {
                get(metrics)
            } else {
                axum::routing::any(fallback_404)
            },
        )
        // Machine-readable API contract (CLOACINA-T-0643 / REQ-001). Same
        // document the `emit-openapi` subcommand writes to disk.
        .get("/openapi.json", || async {
            (
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                crate::openapi::openapi_json(),
            )
        });

    (top, v1)
}

/// Compare the routes of the server with the authorization table, both ways
/// (CLOACINA-T-1055). The server calls it before it listens: a route with no
/// row, or a row with no route, stops the start.
pub fn check_route_coverage(
    table: &crate::routes::authz::AuthzTable,
) -> Result<(), crate::routes::authz::CoverageError> {
    // `/metrics` is registered on the main router in both modes.
    let (top, v1) = registered_routes(true);
    let mut registered = top.registered().to_vec();
    registered.extend_from_slice(v1.registered());
    crate::routes::authz::check_coverage(&registered, table)
}

/// Builds the main router: every route of [`registered_routes`], with the
/// authorization middleware on the whole `/v1` nest. The code adds this one
/// layer after it registers each `/v1` route, so no route can be outside it.
fn build_router_with(state: AppState, serve_metrics: bool) -> Router {
    use axum::{extract::DefaultBodyLimit, middleware};

    let (top, v1) = registered_routes(serve_metrics);
    let (v1, _) = v1.into_parts();
    let v1 = v1.route_layer(middleware::from_fn_with_state(
        state.clone(),
        crate::routes::authz::guard,
    ));
    let (top, _) = top.into_parts();

    top.nest("/v1", v1)
        // COLLIERY-I-0129: with the UI embedded, unmatched non-API paths serve
        // the SPA (assets immutable, index.html no-store); API prefixes keep
        // the JSON 404. Feature-off = today's JSON 404 for everything.
        .fallback({
            #[cfg(feature = "embedded-ui")]
            {
                embedded_ui::ui_fallback
            }
            #[cfg(not(feature = "embedded-ui"))]
            {
                fallback_404
            }
        })
        // Body size limit: the package upload limit, a server setting with a
        // default of 100 MiB (CLOACINA-T-1048).
        .layer(DefaultBodyLimit::max(
            crate::upload_limit::max_request_body_bytes(),
        ))
        // API request metrics (counts by method and status)
        .layer(middleware::from_fn(api_request_metrics))
        // CLOACINA-T-1086: the server's release on every answer.
        .layer(middleware::from_fn(version_header))
        // Request ID + tracing span (outermost — wraps everything)
        .layer(middleware::from_fn(request_id_middleware))
        .with_state(state)
}

/// Middleware that counts API requests by method and status code. It records
/// the handler duration as a histogram.
async fn api_request_metrics(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = request.method().to_string();
    let started = std::time::Instant::now();
    let response = next.run(request).await;
    let elapsed = started.elapsed().as_secs_f64();
    let status = response.status().as_u16().to_string();
    metrics::counter!(
        "cloacina_api_requests_total",
        "method" => method.clone(),
        "status" => status.clone(),
    )
    .increment(1);
    metrics::histogram!(
        "cloacina_api_request_duration_seconds",
        "method" => method,
        "status" => status,
    )
    .record(elapsed);
    response
}

/// Adds the header `x-cloacina-version` with the server's release to every
/// answer (CLOACINA-T-1086). A client reads it to warn when its minor
/// differs; the server refuses no client by version.
async fn version_header(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        cloacina_api_types::version::VERSION_HEADER,
        axum::http::HeaderValue::from_static(cloacina_api_types::version::RELEASE),
    );
    response
}

/// GET /health: the liveness check (no auth, no database).
#[utoipa::path(
    get,
    path = "/health",
    summary = "Liveness",
    description = "Answers 200 while the process runs. Reads no database.",
    tag = "health",
    responses((status = 200, description = "Server process is alive — `{\"status\": \"ok\", \"version\": \"<release>\"}`"))
)]
async fn health() -> impl IntoResponse {
    // CLOACINA-T-1086: the server's release, on a route with no key.
    Json(serde_json::json!({
        "status": "ok",
        "version": cloacina_api_types::version::RELEASE,
    }))
}

/// GET /ready: the readiness check. It checks PLATFORM health only: the
/// database answers, and the embedded Python interpreter works. CLOACINA-T-0916:
/// the health of tenant workloads is NOT part of readiness, on purpose. Before,
/// one crashed computation graph set `/ready` to false on EVERY replica at
/// the same time. Thus one bad package took the whole server fleet out of the
/// load balancer. Crashed graphs stay visible in `GET /v1/health/graphs`
/// (state `stopped` or `crashed`) and in the metrics.
///
/// CLOACINA-T-0919 adds one more PLATFORM check: a wedged Python runtime. Each
/// process has exactly one embedded CPython. Thus a hang at module scope that
/// nothing can interrupt stops the Python package load in the whole process,
/// until a restart. This is a fault of the replica, not of a tenant
/// workload, so it is part of readiness. It is also local to the
/// replica: the import thread of THIS process sets the wedge. This is the
/// property that #231 required.
#[utoipa::path(
    get,
    path = "/ready",
    summary = "Readiness",
    description = "200 when the database answers and the embedded Python runtime works, else 503. The health of tenant workloads is not part of it: a crashed graph shows in `GET /v1/health/graphs` and in the metrics, and does not take a replica out of the load balancer.",
    tag = "health",
    responses(
        (status = 200, description = "Ready: the database answers and the embedded Python runtime works"),
        (status = 503, description = "Not ready. `reason` is one of two fixed strings: `database unreachable`, or `python runtime unavailable; restart required` (the embedded Python runtime is wedged and this process must be restarted). The package that wedged it is named in the server log only."),
    )
)]
async fn ready(State(database): State<Database>) -> impl IntoResponse {
    let db_ready = database_reachable(&database).await;

    // PLATFORM predicate, not workload: this process's embedded interpreter is
    // unusable and only a restart fixes it (CLOACINA-T-0919).
    let wedged = cloacina::python_runtime::python_runtime_wedged_reason();
    ready_response(db_ready, wedged.as_deref())
}

/// Whether the server can get a connection from the pool of its backend
/// (CLOACINA-T-1232).
async fn database_reachable(database: &Database) -> bool {
    match database.backend() {
        #[cfg(feature = "postgres")]
        cloacina::database::BackendType::Postgres => {
            database.get_postgres_connection().await.is_ok()
        }
        #[cfg(feature = "sqlite")]
        cloacina::database::BackendType::Sqlite => database.get_sqlite_connection().await.is_ok(),
        // A workspace build can turn on `cloacina/sqlite` while this crate's
        // `sqlite` feature is off; the server does not run on that backend then.
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

/// The `reason` that `/ready` gives when the embedded Python runtime has a
/// wedge. The text does not change: `/ready` has no auth, and the real reason
/// names the package of a tenant (CLOACINA-T-1025).
const READY_REASON_PYTHON_WEDGED: &str = "python runtime unavailable; restart required";

/// The `/ready` answer for a platform state. `python_wedged` is the
/// detailed reason from the runtime. It never goes into the body. The runtime
/// logs it at error level when the wedge occurs
/// (`cloacina::python_runtime::mark_python_runtime_wedged`).
fn ready_response(
    db_ready: bool,
    python_wedged: Option<&str>,
) -> (StatusCode, Json<serde_json::Value>) {
    if !db_ready {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"status": "not ready", "reason": "database unreachable"})),
        );
    }

    if let Some(detail) = python_wedged {
        tracing::debug!(detail = %detail, "/ready: not ready, python runtime wedged");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"status": "not ready", "reason": READY_REASON_PYTHON_WEDGED})),
        );
    }

    (StatusCode::OK, Json(serde_json::json!({"status": "ready"})))
}

/// GET /metrics: the Prometheus metrics of the recorder that the server installs at start.
#[utoipa::path(
    get,
    path = "/metrics",
    summary = "Prometheus metrics",
    description = "The metrics of the server in the Prometheus text format. With `--metrics-bind`, the metrics are on that listener only and this route answers 404.",
    tag = "health",
    responses(
        (status = 200, description = "Prometheus metrics in the text exposition format", body = String, content_type = "text/plain; version=0.0.4"),
        (status = 404, description = "The server serves metrics on a separate listener (`--metrics-bind`)"),
    ),
)]
async fn metrics(State(state): State<AppState>) -> impl IntoResponse {
    render_metrics(&state.metrics_handle)
}

/// The Prometheus text exposition, shared by the main listener's `/metrics`
/// and the metrics listener.
fn render_metrics(
    handle: &metrics_exporter_prometheus::PrometheusHandle,
) -> axum::response::Response {
    let body = handle.render();
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

/// The fallback for a request that matches no route. It gives the canonical
/// `ApiError` envelope (CLOACINA-T-0595 / API-06). Thus each server error has
/// the same shape, from any handler or from no handler.
async fn fallback_404() -> impl IntoResponse {
    crate::routes::error::ApiError::not_found("not_found", "no route matches this request")
}

/// Waits for a shutdown signal (SIGINT or SIGTERM).
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("Failed to listen for ctrl+c");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("Failed to listen for SIGTERM")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("Received SIGINT — shutting down"),
        _ = terminate => info!("Received SIGTERM — shutting down"),
    }
}

/// Bootstrap: makes a platform admin API key at a start with no live
/// platform admin key (CLOACINA-T-1065). Tenant keys do not count. An
/// operator who lost each platform admin key revokes them in the database
/// and restarts.
///
/// It writes the plaintext key to `<home>/bootstrap-key` with mode 0600, over
/// an older file. The server never logs the key.
async fn bootstrap_admin_key(
    state: &AppState,
    home: &std::path::Path,
    provided_key: Option<&str>,
) -> Result<()> {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let has_admin = dal
        .api_keys()
        .has_live_platform_admin_key()
        .await
        .context("Failed to look for a live platform admin key")?;

    if has_admin {
        info!("A live platform admin key exists — skipping bootstrap");
        return Ok(());
    }

    info!("No live platform admin key found — creating bootstrap admin key");

    let (plaintext, hash) = if let Some(key) = provided_key {
        // Use provided key
        let hash = cloacina::security::api_keys::hash_api_key(key);
        (key.to_string(), hash)
    } else {
        // Auto-generate
        cloacina::security::api_keys::generate_api_key()
    };

    dal.api_keys()
        .create_key(&hash, "bootstrap-admin", None, true, "admin")
        .await
        .with_context(|| {
            if provided_key.is_some() {
                "Failed to create bootstrap admin key. A CLOACINA_BOOTSTRAP_KEY value that \
                 was used before (and revoked) cannot be used again: set a new value"
            } else {
                "Failed to create bootstrap admin key"
            }
        })?;

    // Write plaintext to file (never log it)
    let key_path = home.join("bootstrap-key");
    std::fs::write(&key_path, &plaintext)
        .with_context(|| format!("Failed to write bootstrap key to {}", key_path.display()))?;

    // Set file permissions to owner-only (Unix)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("Failed to set permissions on {}", key_path.display()))?;
    }

    info!(
        "Bootstrap admin key written to {} (mode 0600)",
        key_path.display()
    );

    Ok(())
}

/// The unrevoked keys whose role string is not a role: `(id, name, role)`.
fn keys_with_unknown_role(
    keys: &[cloacina::dal::unified::api_keys::ApiKeyInfo],
) -> Vec<(String, String, String)> {
    keys.iter()
        .filter(|k| !k.revoked && crate::routes::authz::Role::parse(&k.permissions).is_none())
        .map(|k| (k.id.to_string(), k.name.clone(), k.permissions.clone()))
        .collect()
}

/// Logs each unrevoked key whose role is not `read`, `write`, `admin` or
/// `agent`. Such a key authenticates, and each route refuses it
/// (CLOACINA-T-1055). The server logs a read error. It does not stop the start.
async fn warn_keys_with_unknown_role(state: &AppState) {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    match dal.api_keys().list_keys().await {
        Ok(keys) => {
            for (id, name, role) in keys_with_unknown_role(&keys) {
                warn!(
                    key_id = %id,
                    key_name = %name,
                    role = %role,
                    "this API key has a role that is not read, write, admin or agent: it is \
                     refused on every route. Revoke it and create a key with one of the four roles"
                );
            }
        }
        Err(e) => warn!("could not read the API keys to check their roles: {e}"),
    }
}

/// CLOACINA-T-0779, for the demo only: seeds fixed API keys of one tenant each
/// from the `CLOACINA_DEMO_TENANT_KEYS` variable. Thus the demo can show tenant
/// isolation with known keys, as with the bootstrap admin key. The format is a
/// comma-separated list of `tenant:key[:role]` entries, for example
/// `acme:clk_demo_acme_key_0002:admin`. Each entry becomes a key of that
/// tenant, not a platform admin key.
///
/// `tenant_id` is a plain column with no foreign key. Thus the schema of the
/// tenant does not have to exist yet: the first access or seed makes it. A
/// second run is safe: the code ignores a duplicate hash at restart. When the
/// variable has no value, it does nothing, so production deployments do not
/// change.
async fn bootstrap_demo_tenant_keys(state: &AppState) -> Result<()> {
    let spec = std::env::var("CLOACINA_DEMO_TENANT_KEYS").unwrap_or_default();
    if spec.trim().is_empty() {
        return Ok(());
    }

    let dal = cloacina::dal::DAL::new(state.database.clone());
    for entry in spec.split(',').filter(|e| !e.trim().is_empty()) {
        let parts: Vec<&str> = entry.split(':').map(|s| s.trim()).collect();
        if parts.len() < 2 || parts[0].is_empty() || parts[1].is_empty() {
            warn!(
                "CLOACINA_DEMO_TENANT_KEYS: skipping malformed entry '{}'",
                entry
            );
            continue;
        }
        let (tenant, key) = (parts[0], parts[1]);
        let role = parts
            .get(2)
            .copied()
            .filter(|r| !r.is_empty())
            .unwrap_or("admin");
        if crate::routes::authz::Role::parse(role).is_none() {
            warn!(
                "CLOACINA_DEMO_TENANT_KEYS: skipping the key of '{}': '{}' is not a role (read, write, admin, agent)",
                tenant, role
            );
            continue;
        }
        let hash = cloacina::security::api_keys::hash_api_key(key);
        match dal
            .api_keys()
            .create_key(
                &hash,
                &format!("demo-{tenant}-scoped"),
                Some(tenant),
                false,
                role,
            )
            .await
        {
            Ok(_) => info!(
                "CLOACI-T-0779: seeded demo tenant-scoped key for '{}' (role {})",
                tenant, role
            ),
            Err(e) => tracing::debug!(
                "CLOACI-T-0779: demo tenant key for '{}' not created (likely already exists): {}",
                tenant,
                e
            ),
        }
    }

    Ok(())
}

/// Masks the password in a database URL for the log.
/// It calls `cloacina::logging::mask_db_url`, for the tests that use the old name.
fn mask_db_url(url: &str) -> String {
    cloacina::logging::mask_db_url(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use serial_test::serial;
    use std::io::Write;
    use tower::ServiceExt;

    /// CLOACINA-T-1055: the routes that the server registers agree with the
    /// authorization table, with and without `/metrics` on the main listener.
    /// It needs no database.
    #[test]
    fn test_every_registered_route_has_a_row() {
        let table = crate::routes::authz::build_authz_table();
        assert_eq!(check_route_coverage(&table), Ok(()));
        for serve_metrics in [true, false] {
            let (top, v1) = registered_routes(serve_metrics);
            let mut registered = top.registered().to_vec();
            registered.extend_from_slice(v1.registered());
            assert_eq!(registered.len(), table.len());
            assert_eq!(
                crate::routes::authz::check_coverage(&registered, &table),
                Ok(())
            );
        }
    }

    #[test]
    fn test_keys_with_unknown_role_are_found() {
        let key =
            |name: &str, role: &str, revoked: bool| cloacina::dal::unified::api_keys::ApiKeyInfo {
                id: uuid::Uuid::new_v4(),
                name: name.to_string(),
                permissions: role.to_string(),
                created_at: chrono::Utc::now(),
                revoked,
                tenant_id: Some("acme".to_string()),
                is_admin: false,
                expires_at: None,
                issued_via: None,
                max_priority: None,
            };
        let keys = vec![
            key("a", "read", false),
            key("b", "write", false),
            key("c", "admin", false),
            key("d", "agent", false),
            key("e", "owner", false),
            key("f", "owner", true),
            key("g", "", false),
        ];
        let found: Vec<(String, String)> = keys_with_unknown_role(&keys)
            .into_iter()
            .map(|(_, name, role)| (name, role))
            .collect();
        assert_eq!(
            found,
            vec![
                ("e".to_string(), "owner".to_string()),
                ("g".to_string(), String::new())
            ]
        );
    }

    /// A route on the router of the server that has no row fails the check
    /// that the server runs before it listens.
    #[test]
    fn test_a_new_route_with_no_row_stops_the_start() {
        let table = crate::routes::authz::build_authz_table();
        let (top, v1) = registered_routes(true);
        let v1 = v1.post("/tenants/{tenant_id}/forgotten", || async {});
        let mut registered = top.registered().to_vec();
        registered.extend_from_slice(v1.registered());
        let err = crate::routes::authz::check_coverage(&registered, &table).unwrap_err();
        assert_eq!(
            err.routes_without_row,
            vec!["POST /v1/tenants/{tenant_id}/forgotten"]
        );
        // A row taken out of the table fails it the other way.
        let mut short = crate::routes::authz::AuthzTable::default();
        for r in table.rows().iter().skip(1) {
            short.add(r.method.clone(), r.path, r.row);
        }
        let err = check_route_coverage(&short).unwrap_err();
        assert_eq!(err.routes_without_row, vec!["GET /health"]);
    }

    /// The clean-up of the tenants and roles a test makes (CLOACINA-T-1193).
    mod role_cleanup;
    use role_cleanup::Cleanup;

    /// The ownership checks on the agent routes and the delivery socket
    /// (CLOACINA-T-1050, CLOACINA-T-1051, CLOACINA-T-1052).
    mod agent_ownership;

    /// The tasks route gives the error of each failed attempt (CLOACINA-T-1100).
    mod attempt_errors;
    /// Router tests of the audit record (CLOACINA-T-1024).
    mod audit_routes;
    /// The sign-in tabs of the UI connect page (CLOACINA-T-1522).
    mod auth_methods_route;
    /// Router tests of the authorization model (CLOACINA-T-1055).
    mod authz_routes;
    /// Router tests of backfills (CLOACINA-T-1020).
    mod backfill_routes;
    /// Router tests of the run cancel (CLOACINA-T-1166).
    mod execution_cancel_routes;
    /// The context values of an execution (CLOACINA-T-1507).
    mod execution_context;
    /// The server replicas share the one-time key pool (CLOACINA-T-1172).
    mod fleet_key_pool;
    /// A body the server cannot read gets the envelope (CLOACINA-T-1240).
    mod json_body_routes;
    /// The package delete in each build state (CLOACINA-T-1122).
    mod package_delete;
    /// The pool Secret fields through the pool routes (CLOACINA-T-1510).
    mod pool_secrets;
    /// Who set a priority, and the limit that holds it (CLOACINA-T-1123).
    mod priority_publisher;
    /// A run with a priority through the router (CLOACINA-T-1123).
    mod priority_routes;
    /// A run asked for on a replica that has not loaded the package yet
    /// (CLOACINA-T-1312).
    mod replica_package_load;
    /// The tasks route gives why a task waits (CLOACINA-T-1148).
    mod wait_reason;

    /// No maintenance build runs while each due package waits for its next
    /// fetch try (CLOACINA-T-1499).
    mod maintenance_fetch_wait;
    /// The build limits of a package at upload (CLOACINA-T-1485).
    mod package_build_limits;
    /// A signed upload end to end, and the signature check at load
    /// (CLOACINA-T-1062).
    mod package_signing;
    /// The source of a package in the routes, and the refusal of a dirty
    /// source (CLOACINA-T-1372).
    mod package_source;
    mod task_output;
    /// The declarations of the tenants file and its state (CLOACINA-T-1513).
    mod tenant_declarations;
    /// The package sources of a tenant (CLOACINA-T-1483).
    mod tenant_package_sources;
    /// Tenant runners at start, after a publish and at the limit (CLOACINA-T-1031).
    mod tenant_runner_start;
    /// The apply of the tenants file (CLOACINA-T-1515).
    mod tenants_file_apply;
    /// The API refuses writes to what the tenants file declares
    /// (CLOACINA-T-1516).
    mod tenants_file_guard;
    /// The members of the tenants file as OIDC rules (CLOACINA-T-1521).
    mod tenants_file_members;
    /// Router tests of the trusted keys of package signing (CLOACINA-T-1061).
    mod trusted_key_routes;
    /// Workflow secrets of the tenants file (CLOACINA-T-1518).
    mod workflow_secrets;

    /// Server start migrates each tenant schema (CLOACINA-T-1056).
    mod tenant_migrations;

    /// Tenant delete reports a failed drop (CLOACINA-T-1068).
    mod tenant_removal;

    /// Two tenants never share a Kubernetes namespace (CLOACINA-T-1070).
    mod tenant_namespace;

    /// The tenant create steps, called with no request (CLOACINA-T-1514).
    mod tenant_provision;

    /// The event clean-up of one tenant leaves the others (CLOACINA-T-1223).
    mod tenant_event_cleanup;

    /// The build role of a tenant's compiler (CLOACINA-T-1063).
    mod build_role;

    /// The server role of each tenant pool (CLOACINA-T-1080).
    mod server_role;

    /// The reactor state of the graphs of a tenant is in its schema (CLOACINA-T-1080).
    mod reactor_firings_tenant;

    /// The size limits of a reactor in the server process, through the
    /// router (CLOACINA-T-1380).
    mod reactor_limits_in_process;

    /// The global tables move to `cloacina_global`; `public`'s own pool
    /// (CLOACINA-T-1080).
    mod global_split;

    /// The steps that wait for the migration lock, run by two servers at
    /// once (CLOACINA-T-1299).
    mod lock_races;

    /// Key revoke, logout and refresh send the revocation notice (CLOACINA-T-1128).
    mod key_revocation_notice;

    /// A disabled local account's keys fail on each server (CLOACINA-T-1423).
    mod local_account_disable;

    /// Platform admin keys: make, refuse, rotate (CLOACINA-T-1065).
    mod platform_admin_keys;

    /// Key expiry: the optional field, `key_expired`, actuator keys (CLOACINA-T-1083).
    mod agent_key_expiry;

    /// OIDC sessions follow the group map and the IdP (CLOACINA-T-1082).
    mod oidc_group_changes;

    /// The execute and instance routes refuse an undeclared secret binding
    /// (CLOACINA-T-1134).
    mod secret_binding_routes;

    /// The reactor and accumulator routes read the declared slots from the
    /// caller's tenant (CLOACINA-T-1247).
    mod surface_tenant;

    /// A tenant admin lists and revokes the keys of its tenant (CLOACINA-T-1199).
    mod tenant_key_self_service;

    /// The database of these tests. At build time,
    /// `CLOACINA_SERVER_TEST_DATABASE_URL` points them at a different database,
    /// for example a scratch database for one run.
    const TEST_DB_URL: &str = match option_env!("CLOACINA_SERVER_TEST_DATABASE_URL") {
        Some(url) => url,
        None => "postgres://cloacina:cloacina@localhost:15432/cloacina",
    };

    /// One Prometheus recorder for each test process. Each `test_state()`
    /// shares it.
    ///
    /// `install_recorder()` installs the GLOBAL recorder, and it succeeds only
    /// once in a process. The metric macros (`metrics::counter!` and others)
    /// always write to that global recorder. Thus a test that scrapes a
    /// *different* handle sees nothing. Before, each `test_state()` tried to
    /// install. After the first, it used a new handle with no connection, so each
    /// metrics test that did not run first failed. Now one install gives clones of
    /// the same global handle, so the emit and the scrape use one recorder.
    fn shared_test_metrics_handle() -> metrics_exporter_prometheus::PrometheusHandle {
        static HANDLE: std::sync::OnceLock<metrics_exporter_prometheus::PrometheusHandle> =
            std::sync::OnceLock::new();
        HANDLE
            .get_or_init(|| {
                metrics_exporter_prometheus::PrometheusBuilder::new()
                    .install_recorder()
                    .expect("install global test Prometheus recorder")
            })
            .clone()
    }

    /// One shared `DefaultRunner` and its connection pool for the whole test
    /// process. Before, each `test_state()` built its own runner with
    /// `with_config`. That opens a connection pool and background services that
    /// nothing stops. Thus about 90 serial tests made about 90 pools. They used
    /// all of postgres `max_connections` ("too many clients") on hosts with a
    /// small limit (about 100 on macOS; the docker postgres sets 500).
    ///
    /// Each test already uses the same `TEST_DB_URL` database with no reset
    /// between tests. Thus a shared runner changes only the connection count, not
    /// the isolation, and the tests are `#[serial]`. A follow-up of CLOACINA-T-0639.
    async fn shared_test_runner() -> Arc<cloacina::runner::DefaultRunner> {
        static RUNNER: tokio::sync::OnceCell<Arc<cloacina::runner::DefaultRunner>> =
            tokio::sync::OnceCell::const_new();
        RUNNER
            .get_or_init(|| async {
                let runner_config = cloacina::runner::DefaultRunnerConfig::builder()
                    .registry_storage_backend("database")
                    .build()
                    .expect("test config must be valid");
                Arc::new(
                    cloacina::runner::DefaultRunner::with_config(TEST_DB_URL, runner_config)
                        .await
                        .expect("Failed to connect to test database"),
                )
            })
            .await
            .clone()
    }

    /// Makes a test AppState with a real Postgres connection.
    async fn test_state() -> AppState {
        let runner = shared_test_runner().await;

        // Share the one globally-installed recorder so emitted metrics are
        // visible when this state's `/metrics` handle is scraped.
        let test_metrics_handle = shared_test_metrics_handle();

        // Substrate components for the test AppState. Spawned tasks are
        // intentionally omitted here — test fixtures that exercise delivery
        // construct their own relay if needed; the sink and a wake handle are
        // enough for handler-side code to compile and run.
        let _test_delivery_sink = Arc::new(crate::delivery_sink::WsDeliverySink::new());
        let _test_delivery_relay = cloacina::delivery::DeliveryRelay::new(
            cloacina::dal::unified::DAL::new(runner.database().clone()),
            _test_delivery_sink.clone(),
        );
        let _test_delivery_wake = _test_delivery_relay.wake_handle();
        let database = runner.database().clone();
        AppState {
            database: database.clone(),
            runner,
            key_cache: Arc::new(crate::routes::auth::KeyCache::default_cache()),
            endpoint_registry: EndpointRegistry::requiring_tenants(),
            graph_scheduler: Arc::new(ComputationGraphScheduler::new(
                EndpointRegistry::requiring_tenants(),
            )),
            delivery_sink: _test_delivery_sink,
            delivery_wake: _test_delivery_wake,
            agent_registry: Arc::new(crate::agent_registry::AgentRegistry::new(
                database.clone(),
                std::time::Duration::from_secs(90),
            )),
            fleet_coordinator: Arc::new(crate::fleet_coordinator::FleetCoordinator::new()),
            security_config: SecurityConfig::default(),
            // CLOACINA-T-0916: DB-backed, as in production — cross-replica
            // ticket tests rely on it.
            ws_tickets: Arc::new(crate::routes::auth::WsTicketStore::with_db(
                database,
                std::time::Duration::from_secs(60),
            )),
            metrics_handle: test_metrics_handle,
            tenant_databases: Arc::new(TenantDatabaseCache::new(TEST_DB_URL.to_string())),
            tenant_runners: Arc::new(crate::tenant_runner_cache::TenantRunnerCache::new(
                std::num::NonZeroUsize::new(8).expect("test cap"),
                runner_config_for_tenant_cache(
                    None,
                    "default",
                    false,
                    None,
                    None,
                    Default::default(),
                    Default::default(),
                ),
            )),
            tenant_deletion_drain_timeout: std::time::Duration::from_secs(5),
            agent_heartbeat_interval_seconds: cloacina::fleet::DEFAULT_HEARTBEAT_INTERVAL_SECONDS,
            default_max_agents: 4,
            initial_agents: 1,
            authz_table: Arc::new(crate::routes::authz::build_authz_table()),
            oidc: None,
            oidc_policy: Arc::new(crate::oidc::MappingPolicy::default()),
            oidc_login: Arc::new(crate::oidc::LoginFlowStore::new(
                std::time::Duration::from_secs(600),
            )),
            ui_login_methods: None,
            // CLOACINA-T-0923: production defaults. Tests that exercise lockout
            // override this field with a fast-expiring policy.
            login_throttle: crate::routes::local_auth::LoginThrottleConfig::default(),
            // CLOACINA-T-0810: tests don't actuate — a Noop actuator keeps handlers
            // that read `fleet_actuator` constructible without a Docker daemon.
            fleet_actuator: Arc::new(crate::actuator::NoopActuator),
            package_load_mode: cloacina::registry::PackageLoadMode::InProcess,
            build_policy: None,
        }
    }

    /// Makes a test AppState with `require_signatures = true` and a known
    /// `verification_org_id`. The CLOACINA-T-0570 signature tests use it to send uploads
    /// through the verification gate of the upload route.
    async fn test_state_with_signature_required(
        verification_org_id: cloacina::UniversalUuid,
    ) -> AppState {
        let mut state = test_state().await;
        state.security_config = SecurityConfig {
            require_signatures: true,
            verification_org_id: Some(verification_org_id),
            ..SecurityConfig::default()
        };
        state
    }

    /// Makes a bootstrap API key and gives its plaintext.
    async fn create_test_api_key(state: &AppState) -> String {
        let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
        let dal = cloacina::dal::DAL::new(state.database.clone());
        dal.api_keys()
            .create_key(&hash, "test-key", None, true, "admin")
            .await
            .expect("Failed to create test API key");
        plaintext
    }

    // CLOACINA-T-0862: the fleet secret resolver factory (CLOACINA-T-0861 activation).
    // Proves it yields a WORKING, tenant-scoped resolver over a secret written
    // the way the CRUD route writes it — and fails closed with no KEK.
    #[tokio::test]
    #[serial]
    async fn secret_factory_resolves_stored_secret_end_to_end() {
        use crate::fleet_executor::FleetSecretResolverFactory;
        use crate::secrets::ServerFleetSecretResolverFactory;
        use base64::Engine;
        use cloacina::security::tenant_org_id;
        use cloacina::security::{KEK_ENV_VAR, SecretStore};

        let state = test_state().await;
        let kek_bytes = [5u8; 32];
        // SAFETY: the tests that read the KEK are `#[serial]`.
        unsafe {
            std::env::set_var(
                KEK_ENV_VAR,
                base64::engine::general_purpose::STANDARD.encode(kek_bytes),
            )
        };

        // Write a secret into the public tenant the way create_secret does.
        let store = SecretStore::new(cloacina::dal::DAL::new(state.database.clone()));
        let name = format!("factory_test_{}", uuid::Uuid::new_v4().simple());
        let mut fields = std::collections::BTreeMap::new();
        fields.insert("password".to_string(), "fleet-e2e-secret".to_string());
        store
            .create_secret(tenant_org_id("public"), &name, &fields, &kek_bytes)
            .await
            .expect("create secret");

        let factory = ServerFleetSecretResolverFactory::new(
            state.database.clone(),
            state.tenant_databases.clone(),
        );

        // The factory yields a resolver that resolves a granted secret
        // (CLOACINA-T-1081: only the names of the task's grant).
        let granted: std::collections::BTreeSet<String> =
            [name.clone(), "does_not_exist".to_string()].into();
        let resolver = factory
            .resolver_for("public", "any_pkg", &granted)
            .await
            .expect("factory yields a resolver when the KEK is configured");
        let resolved = resolver.resolve(&name).await.expect("resolve");
        assert_eq!(resolved.get("password").unwrap(), "fleet-e2e-secret");

        // An absent granted name is NotFound (never a silent empty).
        assert!(matches!(
            resolver.resolve("does_not_exist").await.unwrap_err(),
            cloacina::SecretResolverError::NotFound(_)
        ));

        // A stored secret outside the grant is refused before any decrypt.
        let narrow: std::collections::BTreeSet<String> = ["other".to_string()].into();
        let resolver = factory
            .resolver_for("public", "any_pkg", &narrow)
            .await
            .expect("factory yields a resolver when the KEK is configured");
        assert!(matches!(
            resolver.resolve(&name).await.unwrap_err(),
            cloacina::SecretResolverError::NotGranted(_)
        ));

        // Fail closed: with the KEK unset the factory yields NO resolver, so a
        // secret-referencing dispatch cannot proceed (never a plaintext leak).
        // SAFETY: the tests that read the KEK are `#[serial]`.
        unsafe { std::env::remove_var(KEK_ENV_VAR) };
        assert!(
            factory
                .resolver_for("public", "any_pkg", &granted)
                .await
                .is_none(),
            "factory must fail closed (None) when CLOACINA_SECRET_KEK is unset"
        );

        // Cleanup.
        // SAFETY: the tests that read the KEK are `#[serial]`.
        unsafe {
            std::env::set_var(
                KEK_ENV_VAR,
                base64::engine::general_purpose::STANDARD.encode(kek_bytes),
            )
        };
        store
            .delete_secret(tenant_org_id("public"), &name)
            .await
            .expect("cleanup delete");
        // SAFETY: the tests that read the KEK are `#[serial]`.
        unsafe { std::env::remove_var(KEK_ENV_VAR) };
    }

    /// Makes an API key of one tenant (not a platform admin) and gives its
    /// plaintext. `role` is the permission string of the key ("read", "write" or
    /// "admin"). The key belongs to `tenant` and is NOT a platform admin. Thus it
    /// can reach only the tenant routes of its own tenant.
    async fn create_tenant_api_key(state: &AppState, tenant: &str, role: &str) -> String {
        let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
        let dal = cloacina::dal::DAL::new(state.database.clone());
        dal.api_keys()
            .create_key(&hash, "tenant-test-key", Some(tenant), false, role)
            .await
            .expect("Failed to create tenant API key");
        plaintext
    }

    /// Sends a request to the router, and gives the status and the body as a `serde_json::Value`.
    async fn send_request(
        app: Router,
        request: axum::http::Request<Body>,
    ) -> (StatusCode, serde_json::Value) {
        let response = app.oneshot(request).await.expect("request failed");
        let status = response.status();
        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let body: serde_json::Value =
            serde_json::from_slice(&body_bytes).unwrap_or(serde_json::json!({}));
        (status, body)
    }

    // ── Request ID middleware ─────────────────────────────────────────

    #[tokio::test]
    #[serial]
    async fn test_request_id_header_present() {
        let state = test_state().await;
        let app = build_router(state);

        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");

        assert_eq!(response.status(), StatusCode::OK);
        let request_id = response.headers().get("x-request-id");
        assert!(
            request_id.is_some(),
            "Response should include X-Request-Id header"
        );
        let id_str = request_id.unwrap().to_str().unwrap();
        assert!(
            uuid::Uuid::parse_str(id_str).is_ok(),
            "X-Request-Id should be a valid UUID, got: {}",
            id_str
        );
    }

    // ── Health / Ready / Metrics ──────────────────────────────────────

    #[tokio::test]
    #[serial]
    async fn test_health_returns_200() {
        let state = test_state().await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "ok");
    }

    /// CLOACINA-T-1086: the server gives its release in `/health` (no key),
    /// and in the header `x-cloacina-version` of each answer, an error answer too.
    #[tokio::test]
    #[serial]
    async fn test_t1086_the_server_tells_its_release() {
        use tower::ServiceExt;
        let release = cloacina_api_types::version::RELEASE;
        let state = test_state().await;
        let app = build_router(state);

        for uri in ["/health", "/v1/tenants", "/no-such-route"] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response
                    .headers()
                    .get("x-cloacina-version")
                    .and_then(|v| v.to_str().ok()),
                Some(release),
                "{uri}"
            );
        }
        let (_, body) = send_request(
            app,
            axum::http::Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(body["version"], release);
    }

    #[tokio::test]
    #[serial]
    async fn test_ready_returns_200_with_db() {
        let state = test_state().await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/ready")
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "ready");
    }

    /// CLOACINA-T-1232: `/ready` checks the database the server runs on. A
    /// healthy SQLite database answers ready.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    #[serial]
    async fn ready_returns_200_on_sqlite() {
        cloacina::python_runtime::reset_python_runtime_wedged_for_tests();
        let dir = tempfile::TempDir::new().unwrap();
        let url = format!("sqlite://{}", dir.path().join("ready.db").display());
        let database = Database::new(&url, "", 2);
        let app = Router::new()
            .route("/ready", axum::routing::get(ready))
            .with_state(database);

        let req = axum::http::Request::builder()
            .uri("/ready")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        assert_eq!(body["status"], "ready");
    }

    /// CLOACINA-T-0919: a wedged embedded Python interpreter is PLATFORM health.
    /// This replica cannot load a Python package any more, and only a restart
    /// repairs it. Thus `/ready` must fail, with a fixed reason that does not name
    /// the package (CLOACINA-T-1025). This does NOT open the #231 hole again. The
    /// import thread of this process sets the wedge, so it cannot spread across
    /// the fleet as a shared tenant workload can.
    #[tokio::test]
    #[serial]
    async fn ready_reports_503_when_python_runtime_is_wedged() {
        let state = test_state().await;

        // Healthy first — proves the 503 below comes from the wedge.
        cloacina::python_runtime::reset_python_runtime_wedged_for_tests();
        let req = axum::http::Request::builder()
            .uri("/ready")
            .body(Body::empty())
            .unwrap();
        let (status, _) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status, StatusCode::OK);

        cloacina::python_runtime::mark_python_runtime_wedged(
            "python runtime wedged by package hostile-loop import hang",
        );

        let req = axum::http::Request::builder()
            .uri("/ready")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(build_router(state), req).await;

        // Restore before any assertion can unwind the test — the flag is
        // process-global and latching in production.
        cloacina::python_runtime::reset_python_runtime_wedged_for_tests();

        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "a wedged python runtime must fail readiness (body: {body})"
        );
        assert_eq!(body["status"], "not ready");
        // CLOACINA-T-1025: `/ready` has no auth, so the package name stays in
        // the server log and the body carries a fixed reason.
        assert_eq!(body["reason"], READY_REASON_PYTHON_WEDGED);
        assert!(
            !body.to_string().contains("hostile-loop"),
            "/ready must not name the package (body: {body})"
        );
    }

    // ── CLOACINA-T-1025: metrics listener, generic /ready reason ──────────

    /// A recorder that is not the global one. It can render `/metrics`, and it
    /// needs no database.
    fn detached_metrics_handle() -> metrics_exporter_prometheus::PrometheusHandle {
        metrics_exporter_prometheus::PrometheusBuilder::new()
            .build_recorder()
            .handle()
    }

    /// The metrics listener serves `/metrics` in the Prometheus text format.
    /// It needs no database.
    #[tokio::test]
    async fn metrics_listener_serves_metrics() {
        let app = metrics_router(detached_metrics_handle());
        let req = axum::http::Request::builder()
            .uri("/metrics")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(req).await.expect("request failed");
        assert_eq!(response.status(), StatusCode::OK);
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(
            content_type.starts_with("text/plain"),
            "got content type {content_type}"
        );
    }

    /// The metrics listener serves only `/metrics`. The API, the probes and the
    /// spec all answer 404 there. It needs no database.
    #[tokio::test]
    async fn metrics_listener_serves_nothing_else() {
        for path in [
            "/",
            "/health",
            "/ready",
            "/openapi.json",
            "/v1/auth/keys",
            "/v1/tenants/acme/workflows",
            "/metrics/extra",
        ] {
            let app = metrics_router(detached_metrics_handle());
            let req = axum::http::Request::builder()
                .uri(path)
                .body(Body::empty())
                .unwrap();
            let (status, body) = send_request(app, req).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "path {path}");
            assert_eq!(
                body["error"], "no route matches this request",
                "path {path}"
            );
        }
    }

    /// `/ready` gives a fixed reason when the Python runtime has a wedge. The
    /// package name in the detail is not in the body. It needs no database.
    #[test]
    fn ready_response_does_not_name_the_package() {
        let (status, Json(body)) = ready_response(
            true,
            Some("python runtime wedged by package hostile-loop import hang"),
        );
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["status"], "not ready");
        assert_eq!(body["reason"], READY_REASON_PYTHON_WEDGED);
        assert!(!body.to_string().contains("hostile-loop"), "body: {body}");
    }

    /// The other two `/ready` answers do not change. It needs no database.
    #[test]
    fn ready_response_database_and_ready_cases() {
        let (status, Json(body)) = ready_response(false, None);
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["reason"], "database unreachable");

        // The database is checked first, as before.
        let (_, Json(body)) = ready_response(false, Some("detail"));
        assert_eq!(body["reason"], "database unreachable");

        let (status, Json(body)) = ready_response(true, None);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "ready");
        assert!(body.get("reason").is_none());
    }

    /// With the metrics listener on, the main listener answers 404 for
    /// `/metrics` and still serves `/health`. Needs Postgres (`test_state`).
    #[tokio::test]
    #[serial]
    async fn main_listener_returns_404_for_metrics_when_metrics_listener_is_on() {
        let state = test_state().await;

        let req = axum::http::Request::builder()
            .uri("/metrics")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(build_router_with(state.clone(), false), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "no route matches this request");

        let req = axum::http::Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();
        let (status, _) = send_request(build_router_with(state.clone(), false), req).await;
        assert_eq!(status, StatusCode::OK);

        // Without the metrics listener the main listener keeps `/metrics`.
        let req = axum::http::Request::builder()
            .uri("/metrics")
            .body(Body::empty())
            .unwrap();
        let response = build_router_with(state, true)
            .oneshot(req)
            .await
            .expect("request failed");
        assert_eq!(response.status(), StatusCode::OK);
    }

    // ── CLOACINA-T-0916: multi-replica truthfulness ─────────────────────────
    //
    // "Two replicas" are simulated as two independent `Database` handles (two
    // connection pools) against the one shared Postgres — exactly the state
    // two server processes behind a load balancer would be in.

    fn second_replica_db() -> cloacina::database::Database {
        cloacina::database::Database::new(TEST_DB_URL, "cloacina", 2)
    }

    /// CLOACINA-T-1015: a result POST of an agent can arrive at a replica that
    /// did not dispatch the task. It must resolve the wait of the replica that
    /// did. Thus the task does not run again after the result-wait timeout.
    ///
    /// Replica A holds the wait and runs the inbox loop with its LISTEN
    /// connection. The POST goes through the real handler on replica B, with its
    /// own coordinator and its own pool. The wait on A must resolve before the
    /// 5 s tick of the loop. This shows the NOTIFY path.
    #[tokio::test]
    #[serial]
    async fn fleet_result_posted_to_another_replica_resolves_the_wait_of_the_dispatcher() {
        use crate::fleet_coordinator::{
            RESULT_INBOX_CHANNEL, run_result_inbox, sweep_result_inbox,
        };
        use cloacina::fleet::{AGENT_PROTOCOL_VERSION, AgentOutcome, AgentResultRequest};

        let replica_a = test_state().await;
        let mut replica_b = test_state().await;
        replica_b.database = second_replica_db();
        let inbox_a = cloacina::dal::DAL::new(replica_a.database.clone());

        // Leftovers of an earlier run would be taken for this test's reports.
        sweep_result_inbox(&inbox_a, std::time::Duration::ZERO)
            .await
            .expect("clear the inbox");

        let wake = cloacina::delivery::WakeHandle::new();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let inbox_loop = tokio::spawn(run_result_inbox(
            replica_a.fleet_coordinator.clone(),
            inbox_a.clone(),
            wake.clone(),
            shutdown_rx.clone(),
        ));
        let listener = tokio::spawn(cloacina::delivery::run_pg_listener(
            TEST_DB_URL.to_string(),
            RESULT_INBOX_CHANNEL.to_string(),
            wake,
            shutdown_rx,
        ));
        // Let the listener connect and the loop take its first tick.
        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;

        let auth = crate::routes::auth::AuthenticatedKey {
            key_id: uuid::Uuid::new_v4(),
            name: "t1015-agent".to_string(),
            permissions: "agent".to_string(),
            // CLOACINA-T-1118: an agent registers with a key of a tenant.
            tenant_id: Some("public".to_string()),
            is_admin: false,
            max_priority: None,
        };
        // CLOACINA-T-1050: a report is taken only from a registered agent
        // that the caller key holds, so the agent registers first (through
        // replica B, with the key that reports).
        let agent_id = format!("t1015-agent-{}", uuid::Uuid::new_v4());
        replica_b
            .agent_registry
            .register(
                cloacina::dal::unified::FleetAgentRegistration {
                    agent_id: agent_id.clone(),
                    target_triple: "aarch64-apple-darwin".to_string(),
                    capabilities: vec![],
                    max_concurrency: 1,
                    cpu_millis: None,
                    memory_bytes: None,
                    agent_version: None,
                    protocol_version: None,
                    plugin_interface_version: None,
                },
                Vec::new(),
                &crate::routes::agent::principal_of(&auth),
            )
            .await
            .expect("registration must persist")
            .expect("a new agent id is free");

        let task_id = cloacina::UniversalUuid::new_v4();
        let rx = replica_a.fleet_coordinator.register_dispatch(
            task_id,
            cloacina::security::ownership::DispatchTarget {
                tenant_id: Some("public".to_string()),
                agent_id: agent_id.clone(),
                dispatch_id: Some("dispatch-1".to_string()),
            },
        );

        let report = AgentResultRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id: agent_id.clone(),
            task_execution_id: task_id.0.to_string(),
            attempt: 1,
            dispatch_id: Some("dispatch-1".to_string()),
            duration_ms: 5,
            outcome: AgentOutcome::Success {
                context: serde_json::json!({"k": "v"}),
            },
            output: None,
        };

        let posted = crate::routes::agent::report_result(
            axum::extract::State(replica_b.clone()),
            axum::Extension(auth.clone()),
            crate::routes::json_body::ApiJson(report.clone()),
        )
        .await;
        assert!(
            posted.is_ok(),
            "replica B accepts a report it has no wait for"
        );
        assert_eq!(
            replica_b.fleet_coordinator.pending_count(),
            0,
            "replica B never had the wait"
        );

        let got = tokio::time::timeout(std::time::Duration::from_secs(4), rx)
            .await
            .expect("the NOTIFY wakes replica A before its slow tick")
            .expect("the wait on replica A is resolved");
        assert_eq!(got.dispatch_id.as_deref(), Some("dispatch-1"));
        assert_eq!(got.agent_id, report.agent_id);
        assert_eq!(replica_a.fleet_coordinator.pending_count(), 0);
        assert!(
            inbox_a
                .fleet_result_inbox()
                .list_for(&[task_id])
                .await
                .unwrap()
                .is_empty(),
            "the taken report leaves no row"
        );

        // A second copy of the report (an agent retry whose first POST did
        // arrive) has no wait anywhere: stored, taken by nobody, gone by age.
        let again = crate::routes::agent::report_result(
            axum::extract::State(replica_b.clone()),
            axum::Extension(auth),
            crate::routes::json_body::ApiJson(report),
        )
        .await;
        assert!(again.is_ok());
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(
            inbox_a
                .fleet_result_inbox()
                .list_for(&[task_id])
                .await
                .unwrap()
                .len(),
            1,
            "a report nobody waits for stays stored and resolves nothing"
        );
        assert_eq!(
            sweep_result_inbox(&inbox_a, std::time::Duration::ZERO)
                .await
                .unwrap(),
            1
        );

        shutdown_tx.send(true).unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), inbox_loop).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), listener).await;
        let _ = replica_b.agent_registry.deregister(&agent_id).await;
    }

    /// A WS ticket that "replica A" makes must redeem on "replica B", and only
    /// once, on either replica.
    #[tokio::test]
    #[serial]
    async fn ws_ticket_minted_on_one_replica_redeems_on_another_once() {
        let state = test_state().await;
        let store_a = crate::routes::auth::WsTicketStore::with_db(
            state.database.clone(),
            std::time::Duration::from_secs(60),
        );
        let store_b = crate::routes::auth::WsTicketStore::with_db(
            second_replica_db(),
            std::time::Duration::from_secs(60),
        );

        let auth = crate::routes::auth::AuthenticatedKey {
            key_id: uuid::Uuid::new_v4(),
            name: "cross-replica-ticket".to_string(),
            permissions: "read".to_string(),
            tenant_id: Some("acme".to_string()),
            is_admin: false,
            max_priority: None,
        };
        let ticket = store_a.issue(auth).await;

        let redeemed = store_b
            .consume(&ticket)
            .await
            .expect("ticket minted on replica A must redeem on replica B");
        assert_eq!(redeemed.name, "cross-replica-ticket");
        assert_eq!(redeemed.tenant_id.as_deref(), Some("acme"));
        assert!(!redeemed.is_admin);

        // Single-use: replays fail on BOTH replicas.
        assert!(store_a.consume(&ticket).await.is_none());
        assert!(store_b.consume(&ticket).await.is_none());
    }

    /// Single use must hold when CONCURRENT redeem attempts arrive on both
    /// replicas. Exactly one attempt wins the atomic CAS.
    #[tokio::test]
    #[serial]
    async fn ws_ticket_single_use_under_concurrent_cross_replica_redeems() {
        let state = test_state().await;
        let store_a = Arc::new(crate::routes::auth::WsTicketStore::with_db(
            state.database.clone(),
            std::time::Duration::from_secs(60),
        ));
        let store_b = Arc::new(crate::routes::auth::WsTicketStore::with_db(
            second_replica_db(),
            std::time::Duration::from_secs(60),
        ));

        let auth = crate::routes::auth::AuthenticatedKey {
            key_id: uuid::Uuid::new_v4(),
            name: "contended-ticket".to_string(),
            permissions: "read".to_string(),
            tenant_id: None,
            is_admin: false,
            max_priority: None,
        };
        let ticket = store_a.issue(auth).await;

        let mut handles = Vec::new();
        for i in 0..8u32 {
            let store = if i % 2 == 0 {
                store_a.clone()
            } else {
                store_b.clone()
            };
            let ticket = ticket.clone();
            handles.push(tokio::spawn(async move {
                store.consume(&ticket).await.is_some()
            }));
        }
        let mut successes = 0;
        for h in handles {
            if h.await.expect("redeem task must not panic") {
                successes += 1;
            }
        }
        assert_eq!(
            successes, 1,
            "exactly one concurrent redeemer may win the single-use CAS"
        );
    }

    /// Roster reads (selection, tenant guard, heartbeats) must see an agent
    /// that registers and sends heartbeats through a DIFFERENT replica. The sweep
    /// of dead agents must also evict across replicas, exactly once.
    #[tokio::test]
    #[serial]
    async fn agent_roster_selection_and_reclaim_see_other_replicas_agents() {
        let state = test_state().await;
        let registry_a = crate::agent_registry::AgentRegistry::new(
            state.database.clone(),
            std::time::Duration::from_secs(60),
        );
        let registry_b = crate::agent_registry::AgentRegistry::new(
            second_replica_db(),
            std::time::Duration::from_secs(60),
        );

        let agent_id = format!("t0916-agent-{}", uuid::Uuid::new_v4().simple());
        let tenant = format!("t0916-tenant-{}", uuid::Uuid::new_v4().simple());
        let owner_key = cloacina::security::ownership::Principal {
            key_id: uuid::Uuid::new_v4(),
            tenant_id: Some(tenant.clone()),
            is_admin: false,
        };
        registry_a
            .register(
                cloacina::dal::unified::FleetAgentRegistration {
                    agent_id: agent_id.clone(),
                    target_triple: "aarch64-apple-darwin".to_string(),
                    capabilities: vec![],
                    max_concurrency: 4,
                    // CLOACINA-T-1027: the agent's totals are on the roster
                    // row, so every replica packs against the same size.
                    cpu_millis: Some(4000),
                    memory_bytes: Some(32 << 30),
                    agent_version: None,
                    protocol_version: None,
                    plugin_interface_version: None,
                },
                Vec::new(),
                &owner_key,
            )
            .await
            .expect("registration must persist")
            .expect("a new agent id is free");

        // Replica B sees the agent as live, with the right tenant.
        let live_b = registry_b.live_agents().await.expect("roster read");
        let seen = live_b
            .iter()
            .find(|a| a.agent_id == agent_id)
            .expect("agent registered via replica A must be live on replica B");
        assert_eq!(seen.tenant_id.as_deref(), Some(tenant.as_str()));
        assert_eq!(seen.cpu_millis, Some(4000));
        assert_eq!(seen.memory_bytes, Some(32 << 30));
        assert_eq!(
            registry_b.agent_owner(&agent_id).await.expect("lookup"),
            Some(cloacina::security::ownership::AgentOwner {
                tenant_id: Some(tenant.clone()),
                owner_key_id: Some(owner_key.key_id),
            }),
            "the ownership guard must resolve the tenant and the owner key on any replica"
        );

        // Same-tenant selection on replica B picks it.
        let chosen = crate::agent_registry::select_fleet_agent(
            &live_b,
            &Some(tenant.clone()),
            &None,
            &crate::agent_registry::TaskDemand::pool(cloacina_api_types::DEFAULT_AGENT_POOL),
            &crate::agent_registry::FleetLoad::new(),
        )
        .expect("selection must see the other replica's agent");
        assert_eq!(chosen.agent_id, agent_id);

        // A heartbeat landing on replica B does NOT flap ("not registered").
        assert!(
            registry_b
                .record_heartbeat(&agent_id, 2, 2)
                .await
                .expect("heartbeat persist"),
            "heartbeat must succeed on a replica the agent did not register with"
        );

        // Dead-agent sweep: with a min (1s) liveness window on replica B, the
        // agent goes stale after ~1s and the sweep — running on B — evicts the
        // agent registered via A, exactly once.
        let sweeper_b = crate::agent_registry::AgentRegistry::new(
            second_replica_db(),
            std::time::Duration::from_secs(1),
        );
        tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
        let dead = sweeper_b.sweep_dead().await.expect("sweep");
        assert!(
            dead.iter().any(|a| a.agent_id == agent_id),
            "sweep on replica B must evict the stale agent registered via A"
        );
        // Exactly once: a second sweep owns nothing for this agent.
        let dead_again = sweeper_b.sweep_dead().await.expect("sweep");
        assert!(
            !dead_again.iter().any(|a| a.agent_id == agent_id),
            "an evicted agent must not be reclaimable twice"
        );
        // And it is gone from every replica's live view.
        let live_a = registry_a.live_agents().await.expect("roster read");
        assert!(!live_a.iter().any(|a| a.agent_id == agent_id));
    }

    /// CLOACINA-T-0916 acceptance: a crashed computation graph must NOT fail
    /// `/ready`. Before, one bad package took each replica out of the load
    /// balancer at once. The crash stays visible in `GET /v1/health/graphs`.
    #[tokio::test]
    #[serial]
    async fn ready_stays_200_with_crashed_graph_visible_in_health_routes() {
        use cloacina::computation_graph::accumulator::{
            Accumulator, AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender,
            CheckpointHandle, accumulator_runtime,
        };
        use cloacina::computation_graph::reactor::{
            CompiledGraphFn, InputStrategy, ReactionCriteria,
        };
        use cloacina::computation_graph::scheduler::{
            AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
            ComputationGraphDeclaration, ReactorDeclaration,
        };
        use cloacina::computation_graph::types::GraphResult;
        use cloacina::computation_graph::{InputCache, SourceName};
        use tokio::sync::{mpsc, watch};

        /// A passthrough accumulator. It is a copy of the test factory of the scheduler.
        struct PassthroughFactory;
        impl AccumulatorFactory for PassthroughFactory {
            fn spawn(
                &self,
                name: String,
                boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
                shutdown_rx: watch::Receiver<bool>,
                config: AccumulatorSpawnConfig,
            ) -> (mpsc::Sender<Vec<u8>>, tokio::task::JoinHandle<()>) {
                let (socket_tx, socket_rx) = mpsc::channel(64);

                struct Passthrough;
                #[async_trait::async_trait]
                impl Accumulator for Passthrough {
                    type Output = serde_json::Value;
                    fn process(&mut self, event: Vec<u8>) -> Option<serde_json::Value> {
                        serde_json::from_slice(&event).ok()
                    }
                }

                let checkpoint = config
                    .dal
                    .map(|dal| CheckpointHandle::new(dal, config.graph_name.clone(), name.clone()));
                let sender = BoundarySender::with_freshness(
                    boundary_tx,
                    SourceName::new(&name),
                    config.freshness.clone(),
                );
                let ctx = AccumulatorContext {
                    output: sender,
                    name: name.clone(),
                    shutdown: shutdown_rx,
                    checkpoint,
                    health: config.health_tx,
                };
                let handle = tokio::spawn(accumulator_runtime(
                    Passthrough,
                    ctx,
                    socket_rx,
                    AccumulatorRuntimeConfig::default(),
                ));
                (socket_tx, handle)
            }
        }

        // Share ONE endpoint registry between the routes and the scheduler so
        // both the event push and the health API see the same graph.
        let mut state = test_state().await;
        let registry = EndpointRegistry::new();
        state.endpoint_registry = registry.clone();
        state.graph_scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));

        // A graph whose compiled fn PANICS on fire — the reactor task dies,
        // which is exactly the "crashed CG" condition that used to flip
        // /ready false replica-wide.
        let graph_fn: CompiledGraphFn = Arc::new(|_cache: InputCache| {
            Box::pin(async {
                panic!("t0916: deliberate graph crash");
                #[allow(unreachable_code)]
                GraphResult::completed(vec![])
            })
        });
        let decl = ComputationGraphDeclaration {
            name: "t0916_crash_graph".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: "t0916_alpha".to_string(),
                factory: Arc::new(PassthroughFactory),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionCriteria::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: None,
            reactor_name: None,
            topology: None,
        };
        state
            .graph_scheduler
            .load_graph(decl)
            .await
            .expect("graph loads");

        // Fire it: push one event, then wait for the reactor task to die.
        registry
            .send_to_accumulator(
                "t0916_alpha",
                cloacina::computation_graph::registry::EndpointScope::untenanted(),
                b"{\"v\":1}".to_vec(),
            )
            .await
            .expect("event push");
        let mut crashed = false;
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let graphs = state.graph_scheduler.list_graphs().await;
            if graphs
                .iter()
                .any(|g| g.name == "t0916_crash_graph" && !g.running)
            {
                crashed = true;
                break;
            }
        }
        assert!(crashed, "the deliberately-panicking graph must crash");

        let admin_key = create_test_api_key(&state).await;
        let app = build_router(state);

        // /ready stays 200 — platform (DB) health only, not tenant workloads.
        let (status, body) = send_request(
            app.clone(),
            axum::http::Request::builder()
                .uri("/ready")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "a crashed CG must not fail /ready (got body: {body})"
        );
        assert_eq!(body["status"], "ready");

        // ... while the crash IS visible via the graph-health route.
        let (status, body) = send_request(
            app,
            axum::http::Request::builder()
                .uri("/v1/health/graphs")
                .header("Authorization", format!("Bearer {admin_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().expect("items array");
        assert!(
            items.iter().any(|g| g["name"] == "t0916_crash_graph"),
            "the crashed graph must remain visible via /v1/health/graphs: {body}"
        );
    }

    /// CLOACINA-T-1053: on a server, a graph of the `public` tenant carries the
    /// tenant `public`, and "no tenant" on a key grants nothing.
    ///
    /// - The load refuses a graph with no tenant.
    /// - A key of another tenant does not see the `public` graph, and cannot
    ///   inject into it or fire it. A key with no tenant that is not an admin
    ///   (an OIDC `_` rule) also cannot.
    /// - The key with no tenant still reads `whoami`.
    /// - A `public` key and the admin key see the graph.
    #[tokio::test]
    #[serial]
    async fn t1053_public_graph_is_closed_to_other_tenants_and_no_tenant_keys() {
        use cloacina::computation_graph::reactor::{
            CompiledGraphFn, InputStrategy, ReactionCriteria,
        };
        use cloacina::computation_graph::scheduler::{
            AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
            ComputationGraphDeclaration, ReactorDeclaration,
        };
        use cloacina::computation_graph::types::GraphResult;
        use cloacina::computation_graph::{InputCache, SourceName};
        use tokio::sync::{mpsc, watch};

        /// An accumulator that reads its socket and emits nothing.
        struct DrainFactory;
        impl AccumulatorFactory for DrainFactory {
            fn spawn(
                &self,
                _name: String,
                _boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
                mut shutdown_rx: watch::Receiver<bool>,
                _config: AccumulatorSpawnConfig,
            ) -> (mpsc::Sender<Vec<u8>>, tokio::task::JoinHandle<()>) {
                let (socket_tx, mut socket_rx) = mpsc::channel::<Vec<u8>>(64);
                let handle = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            changed = shutdown_rx.changed() => {
                                if changed.is_err() || *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                            event = socket_rx.recv() => {
                                if event.is_none() {
                                    break;
                                }
                            }
                        }
                    }
                });
                (socket_tx, handle)
            }
        }

        fn decl(tenant: Option<&str>) -> ComputationGraphDeclaration {
            let graph_fn: CompiledGraphFn =
                Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));
            ComputationGraphDeclaration {
                name: "t1053_public_graph".to_string(),
                accumulators: vec![AccumulatorDeclaration {
                    name: "t1053_public_acc".to_string(),
                    factory: Arc::new(DrainFactory),
                }],
                reactor: ReactorDeclaration {
                    criteria: ReactionCriteria::WhenAny,
                    strategy: InputStrategy::Latest,
                    graph_fn,
                    constructor: None,
                },
                tenant_id: tenant.map(str::to_string),
                reactor_name: Some("t1053_public_rx".to_string()),
                topology: None,
            }
        }

        // The registry and the scheduler as `run` builds them.
        let mut state = test_state().await;
        let registry = EndpointRegistry::requiring_tenants();
        state.endpoint_registry = registry.clone();
        state.graph_scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));

        let err = state
            .graph_scheduler
            .load_graph(decl(None))
            .await
            .expect_err("the server refuses a graph with no tenant");
        assert!(err.contains("has no tenant"), "{err}");
        state
            .graph_scheduler
            .load_graph(decl(Some("public")))
            .await
            .expect("the public graph loads");

        let admin_key = create_test_api_key(&state).await;
        let public_key = create_tenant_api_key(&state, "public", "admin").await;
        let acme_key = create_tenant_api_key(&state, "t1053_acme", "admin").await;
        // The key an OIDC `_` rule mints: no tenant, not a platform admin.
        let no_tenant_key = {
            let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
            cloacina::dal::DAL::new(state.database.clone())
                .api_keys()
                .create_key(&hash, "t1053-no-tenant", None, false, "admin")
                .await
                .expect("create the no-tenant key");
            plaintext
        };
        let scheduler = state.graph_scheduler.clone();
        let app = build_router(state);

        let get = |uri: &str, key: &str| {
            axum::http::Request::builder()
                .uri(uri)
                .header("Authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap()
        };
        let post = |uri: &str, key: &str, body: serde_json::Value| {
            axum::http::Request::builder()
                .method("POST")
                .uri(uri)
                .header("Authorization", format!("Bearer {key}"))
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let names = |body: &serde_json::Value| -> Vec<String> {
            body["items"]
                .as_array()
                .expect("items array")
                .iter()
                .filter_map(|i| i["name"].as_str().map(str::to_string))
                .collect()
        };

        for (who, key) in [("another tenant", &acme_key), ("no tenant", &no_tenant_key)] {
            for uri in [
                "/v1/health/graphs",
                "/v1/health/reactors",
                "/v1/health/accumulators",
            ] {
                let (status, body) = send_request(app.clone(), get(uri, key)).await;
                assert_eq!(status, StatusCode::OK, "{who}: GET {uri}: {body}");
                assert!(
                    !names(&body).iter().any(|n| n.starts_with("t1053_public_")),
                    "{who}: GET {uri} must not list the public graph: {body}"
                );
            }
            let (status, _) = send_request(
                app.clone(),
                get("/v1/health/graphs/t1053_public_graph", key),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{who}: graph detail");
            let (status, _) = send_request(
                app.clone(),
                get("/v1/health/reactors/t1053_public_rx/fires", key),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{who}: reactor fires");

            let (status, body) = send_request(
                app.clone(),
                post(
                    "/v1/health/accumulators/t1053_public_acc/inject",
                    key,
                    serde_json::json!({ "event": { "v": 1 } }),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{who}: inject: {body}");
            let (status, body) = send_request(
                app.clone(),
                post(
                    "/v1/health/reactors/t1053_public_rx/fire",
                    key,
                    serde_json::json!({ "mode": "force_fire" }),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{who}: fire: {body}");
        }

        // What the key with no tenant keeps: its own session routes.
        let (status, body) =
            send_request(app.clone(), get("/v1/auth/whoami", &no_tenant_key)).await;
        assert_eq!(status, StatusCode::OK, "whoami: {body}");

        // The public tenant's own key and the platform admin see the graph.
        for (who, key) in [("public", &public_key), ("admin", &admin_key)] {
            let (status, body) = send_request(app.clone(), get("/v1/health/graphs", key)).await;
            assert_eq!(status, StatusCode::OK, "{who}: {body}");
            assert!(
                names(&body).contains(&"t1053_public_graph".to_string()),
                "{who} must see the public graph: {body}"
            );
        }
        let (status, body) = send_request(
            app.clone(),
            post(
                "/v1/health/accumulators/t1053_public_acc/inject",
                &public_key,
                serde_json::json!({ "event": { "v": 1 } }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "public inject: {body}");

        scheduler.shutdown_all().await;
    }

    /// CLOACINA-T-1195: the reactor and accumulator interface routes check
    /// the tenant of the caller, as the fires routes do. A key of another
    /// tenant gets 404 for each. The key of the owner tenant and the platform
    /// admin get 200.
    #[tokio::test]
    #[serial]
    async fn t1195_interface_routes_refuse_another_tenant() {
        use cloacina::computation_graph::reactor::{
            CompiledGraphFn, InputStrategy, ReactionCriteria,
        };
        use cloacina::computation_graph::scheduler::{
            AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
            ComputationGraphDeclaration, ReactorDeclaration,
        };
        use cloacina::computation_graph::types::GraphResult;
        use cloacina::computation_graph::{InputCache, SourceName};
        use tokio::sync::{mpsc, watch};

        /// An accumulator that reads its socket and emits nothing.
        struct DrainFactory;
        impl AccumulatorFactory for DrainFactory {
            fn spawn(
                &self,
                _name: String,
                _boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
                mut shutdown_rx: watch::Receiver<bool>,
                _config: AccumulatorSpawnConfig,
            ) -> (mpsc::Sender<Vec<u8>>, tokio::task::JoinHandle<()>) {
                let (socket_tx, mut socket_rx) = mpsc::channel::<Vec<u8>>(64);
                let handle = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            changed = shutdown_rx.changed() => {
                                if changed.is_err() || *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                            event = socket_rx.recv() => {
                                if event.is_none() {
                                    break;
                                }
                            }
                        }
                    }
                });
                (socket_tx, handle)
            }
        }

        let graph_fn: CompiledGraphFn =
            Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));
        let decl = ComputationGraphDeclaration {
            name: "t1195_graph".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: "t1195_acc".to_string(),
                factory: Arc::new(DrainFactory),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionCriteria::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: Some("public".to_string()),
            reactor_name: Some("t1195_rx".to_string()),
            topology: None,
        };

        let mut state = test_state().await;
        let registry = EndpointRegistry::requiring_tenants();
        state.endpoint_registry = registry.clone();
        state.graph_scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));
        state
            .graph_scheduler
            .load_graph(decl)
            .await
            .expect("the public graph loads");

        let admin_key = create_test_api_key(&state).await;
        let public_key = create_tenant_api_key(&state, "public", "read").await;
        let other_key = create_tenant_api_key(&state, "t1195_other", "admin").await;
        let scheduler = state.graph_scheduler.clone();
        let app = build_router(state);

        let get = |uri: &str, key: &str| {
            axum::http::Request::builder()
                .uri(uri)
                .header("Authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap()
        };
        let routes = [
            (
                "/v1/health/reactors/t1195_rx/interface",
                "reactor_not_found",
            ),
            (
                "/v1/health/accumulators/t1195_acc/interface",
                "accumulator_not_found",
            ),
        ];

        for (uri, code) in routes {
            let (status, body) = send_request(app.clone(), get(uri, &other_key)).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "another tenant: {uri}: {body}"
            );
            assert_eq!(body["code"], code, "another tenant: {uri}: {body}");
            for (who, key) in [("public", &public_key), ("admin", &admin_key)] {
                let (status, body) = send_request(app.clone(), get(uri, key)).await;
                assert_eq!(status, StatusCode::OK, "{who}: {uri}: {body}");
            }
        }

        scheduler.shutdown_all().await;
    }

    #[tokio::test]
    #[serial]
    async fn test_metrics_returns_prometheus_format() {
        let state = test_state().await;

        // Record some test metrics so the output isn't empty
        metrics::counter!(
            "cloacina_workflows_total",
            "status" => "completed",
            "reason" => "ok",
        )
        .increment(3);
        metrics::counter!(
            "cloacina_tasks_total",
            "status" => "completed",
            "reason" => "ok",
        )
        .increment(10);
        metrics::counter!(
            "cloacina_tasks_total",
            "status" => "failed",
            "reason" => "task_error",
        )
        .increment(2);

        let app = build_router(state);

        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");

        assert_eq!(response.status(), StatusCode::OK);

        let content_type = response
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            content_type.contains("text/plain"),
            "Content-Type should be text/plain for Prometheus, got: {}",
            content_type
        );

        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let text = String::from_utf8_lossy(&body_bytes);

        // Verify Prometheus text format: HELP, TYPE, and metric lines
        assert!(
            text.contains("cloacina_workflows_total"),
            "Metrics should contain workflow counters. Got:\n{}",
            text
        );
        assert!(
            text.contains("cloacina_tasks_total"),
            "Metrics should contain task counters. Got:\n{}",
            text
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_scheduler_loop_metrics_emit() {
        let state = test_state().await;

        // Emit each new scheduler-loop metric exactly as the production code does.
        // Mirrors:
        //   - executor/thread_task_executor.rs claim_for_runner → {claimed, contended}
        //   - execution_planner/scheduler_loop.rs dispatch_ready_tasks (no work) → empty
        //   - executor/thread_task_executor.rs heartbeat loop on Ok
        //   - execution_planner/stale_claim_sweeper.rs after mark_ready succeeds
        metrics::counter!(
            "cloacina_scheduler_claim_attempts_total",
            "outcome" => "claimed",
        )
        .increment(1);
        metrics::counter!(
            "cloacina_scheduler_claim_attempts_total",
            "outcome" => "contended",
        )
        .increment(1);
        metrics::counter!(
            "cloacina_scheduler_claim_attempts_total",
            "outcome" => "empty",
        )
        .increment(1);
        metrics::counter!("cloacina_scheduler_heartbeat_writes_total").increment(1);
        metrics::counter!("cloacina_scheduler_stale_claims_swept_total").increment(1);

        let app = build_router(state);
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");

        assert_eq!(response.status(), StatusCode::OK);
        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let text = String::from_utf8_lossy(&body_bytes);

        // Each new metric registered with describe_counter! and emitted at least once
        // must appear in the exposition output.
        assert!(
            text.contains("cloacina_scheduler_claim_attempts_total"),
            "Missing claim_attempts_total in /metrics output:\n{}",
            text
        );
        // All three outcome label values must be present.
        for outcome in ["claimed", "contended", "empty"] {
            assert!(
                text.contains(&format!(
                    "cloacina_scheduler_claim_attempts_total{{outcome=\"{}\"}}",
                    outcome
                )),
                "Missing outcome={} label in claim_attempts_total. Got:\n{}",
                outcome,
                text
            );
        }
        assert!(
            text.contains("cloacina_scheduler_heartbeat_writes_total"),
            "Missing heartbeat_writes_total in /metrics output:\n{}",
            text
        );
        assert!(
            text.contains("cloacina_scheduler_stale_claims_swept_total"),
            "Missing stale_claims_swept_total in /metrics output:\n{}",
            text
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_supervisor_health_metrics_emit() {
        let state = test_state().await;

        // Emit each new supervisor / health metric exactly as the production
        // code does. Mirrors:
        //   - computation_graph/scheduler.rs check_and_restart_failed →
        //     supervisor_restarts_total at reactor + accumulator restart paths
        //   - computation_graph/scheduler.rs emit_health_metrics →
        //     component_health gauge from supervision tick
        metrics::counter!(
            "cloacina_supervisor_restarts_total",
            "graph" => "test_graph",
            "component" => "reactor",
            "reason" => "panic",
        )
        .increment(1);
        metrics::counter!(
            "cloacina_supervisor_restarts_total",
            "graph" => "test_graph",
            "component" => "acc_a",
            "reason" => "error",
        )
        .increment(1);

        for state_label in ["healthy", "degraded", "starting", "stopped", "crashed"] {
            let value = if state_label == "healthy" { 1.0 } else { 0.0 };
            metrics::gauge!(
                "cloacina_component_health",
                "graph" => "test_graph",
                "component" => "reactor",
                "state" => state_label,
            )
            .set(value);
        }

        let app = build_router(state);
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");

        assert_eq!(response.status(), StatusCode::OK);
        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let text = String::from_utf8_lossy(&body_bytes);

        assert!(
            text.contains("cloacina_supervisor_restarts_total"),
            "Missing supervisor_restarts_total in /metrics output:\n{}",
            text
        );
        // Both bounded reasons must round-trip through the exporter.
        for reason in ["panic", "error"] {
            assert!(
                text.contains(&format!("reason=\"{}\"", reason)),
                "Missing reason={} in supervisor restarts. Got:\n{}",
                reason,
                text
            );
        }
        assert!(
            text.contains("cloacina_component_health"),
            "Missing component_health gauge in /metrics output:\n{}",
            text
        );
        // Exactly one state==1 invariant: assert all five state values appear
        // (one as 1, four as 0).
        for state_label in ["healthy", "degraded", "starting", "stopped", "crashed"] {
            assert!(
                text.contains(&format!("state=\"{}\"", state_label)),
                "Missing state={} in component_health. Got:\n{}",
                state_label,
                text
            );
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_accumulator_metrics_emit() {
        let state = test_state().await;

        // Emit each accumulator metric exactly as the production runtimes do.
        for kind in ["passthrough", "stream", "polling", "batch"] {
            metrics::counter!(
                "cloacina_accumulator_events_total",
                "graph" => "test_graph",
                "accumulator" => format!("acc_{}", kind),
                "kind" => kind,
            )
            .increment(1);
            metrics::histogram!(
                "cloacina_accumulator_emit_duration_seconds",
                "graph" => "test_graph",
                "accumulator" => format!("acc_{}", kind),
            )
            .record(0.001);
        }
        metrics::gauge!(
            "cloacina_accumulator_buffer_depth",
            "graph" => "test_graph",
            "accumulator" => "acc_batch",
        )
        .set(42.0);
        metrics::counter!(
            "cloacina_accumulator_checkpoint_writes_total",
            "graph" => "test_graph",
            "accumulator" => "acc_passthrough",
        )
        .increment(1);

        let app = build_router(state);
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");

        assert_eq!(response.status(), StatusCode::OK);
        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let text = String::from_utf8_lossy(&body_bytes);

        // All four kind label values must round-trip
        for kind in ["passthrough", "stream", "polling", "batch"] {
            assert!(
                text.contains(&format!("kind=\"{}\"", kind)),
                "Missing kind={} in accumulator_events_total. Got:\n{}",
                kind,
                text
            );
        }
        assert!(
            text.contains("cloacina_accumulator_emit_duration_seconds"),
            "Missing emit_duration histogram in /metrics output:\n{}",
            text
        );
        assert!(
            text.contains("cloacina_accumulator_buffer_depth"),
            "Missing buffer_depth gauge in /metrics output:\n{}",
            text
        );
        assert!(
            text.contains("cloacina_accumulator_checkpoint_writes_total"),
            "Missing checkpoint_writes_total in /metrics output:\n{}",
            text
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_reactor_metrics_emit() {
        let state = test_state().await;

        for strategy in ["when_any", "when_all", "sequential"] {
            metrics::counter!(
                "cloacina_reactor_fires_total",
                "graph" => "test_graph",
                "reactor" => "test_reactor",
                "strategy" => strategy,
            )
            .increment(1);
        }
        metrics::histogram!(
            "cloacina_reactor_fire_duration_seconds",
            "graph" => "test_graph",
            "reactor" => "test_reactor",
        )
        .record(0.002);
        for source in ["src_a", "src_b"] {
            metrics::gauge!(
                "cloacina_reactor_cache_age_seconds",
                "graph" => "test_graph",
                "reactor" => "test_reactor",
                "source" => source,
            )
            .set(1.5);
        }

        let app = build_router(state);
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");
        assert_eq!(response.status(), StatusCode::OK);
        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let text = String::from_utf8_lossy(&body_bytes);

        for strategy in ["when_any", "when_all", "sequential"] {
            assert!(
                text.contains(&format!("strategy=\"{}\"", strategy)),
                "Missing strategy={} in reactor_fires_total. Got:\n{}",
                strategy,
                text
            );
        }
        assert!(
            text.contains("cloacina_reactor_fire_duration_seconds"),
            "Missing fire_duration histogram in /metrics output:\n{}",
            text
        );
        assert!(
            text.contains("cloacina_reactor_cache_age_seconds"),
            "Missing cache_age gauge in /metrics output:\n{}",
            text
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_ws_metrics_emit() {
        let state = test_state().await;

        for endpoint in ["accumulator", "reactor"] {
            metrics::gauge!(
                "cloacina_ws_connections_active",
                "endpoint" => endpoint,
            )
            .set(1.0);
            for direction in ["in", "out"] {
                metrics::counter!(
                    "cloacina_ws_messages_total",
                    "endpoint" => endpoint,
                    "direction" => direction,
                )
                .increment(1);
            }
        }
        for reason in [
            "ticket_expired",
            "invalid_key",
            "tenant_mismatch",
            "not_authorized",
        ] {
            metrics::counter!(
                "cloacina_ws_auth_failures_total",
                "reason" => reason,
            )
            .increment(1);
        }

        let app = build_router(state);
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");
        assert_eq!(response.status(), StatusCode::OK);
        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let text = String::from_utf8_lossy(&body_bytes);

        for endpoint in ["accumulator", "reactor"] {
            assert!(
                text.contains(&format!("endpoint=\"{}\"", endpoint)),
                "Missing endpoint={} label. Got:\n{}",
                endpoint,
                text
            );
        }
        for direction in ["in", "out"] {
            assert!(
                text.contains(&format!("direction=\"{}\"", direction)),
                "Missing direction={} label in ws_messages_total. Got:\n{}",
                direction,
                text
            );
        }
        for reason in [
            "ticket_expired",
            "invalid_key",
            "tenant_mismatch",
            "not_authorized",
        ] {
            assert!(
                text.contains(&format!("reason=\"{}\"", reason)),
                "Missing reason={} in ws_auth_failures_total. Got:\n{}",
                reason,
                text
            );
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_persist_failure_metrics_emit() {
        let state = test_state().await;

        for kind in [
            "cache_serialize",
            "dirty_serialize",
            "seq_serialize",
            "save",
        ] {
            metrics::counter!(
                "cloacina_reactor_persist_failures_total",
                "graph" => "test_graph",
                "reactor" => "test_reactor",
                "kind" => kind,
            )
            .increment(1);
        }
        for kind in ["checkpoint", "boundary", "batch_buffer"] {
            metrics::counter!(
                "cloacina_accumulator_persist_failures_total",
                "graph" => "test_graph",
                "accumulator" => "acc0",
                "kind" => kind,
            )
            .increment(1);
        }

        let app = build_router(state);
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");
        assert_eq!(response.status(), StatusCode::OK);
        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let text = String::from_utf8_lossy(&body_bytes);

        for kind in [
            "cache_serialize",
            "dirty_serialize",
            "seq_serialize",
            "save",
        ] {
            assert!(
                text.contains(&format!(
                    "cloacina_reactor_persist_failures_total{{graph=\"test_graph\",kind=\"{}\"",
                    kind
                )) || text.contains(&format!("kind=\"{}\"", kind)),
                "Missing kind={} in reactor_persist_failures_total. Got:\n{}",
                kind,
                text
            );
        }
        for kind in ["checkpoint", "boundary", "batch_buffer"] {
            assert!(
                text.contains(&format!("kind=\"{}\"", kind)),
                "Missing kind={} in accumulator_persist_failures_total. Got:\n{}",
                kind,
                text
            );
        }
    }

    /// Labels that the cardinality guard leaves out of a label set
    /// (CLOACINA-T-1104):
    ///
    /// - `le` and `quantile`: the series of one histogram or one summary. The
    ///   exporter writes a histogram with no buckets as a summary, with 7
    ///   `quantile` lines for each label set. They are a fixed number, not a
    ///   label that grows.
    /// - `tenant`: one value for each tenant (see "Metric reference" in the
    ///   metrics catalog). The tests share one recorder. Thus a scrape has the
    ///   tenants of all the tests that ran before. The guard counts the label
    ///   sets of one tenant.
    const CARDINALITY_IGNORED_LABELS: &[&str] = &["le", "quantile", "tenant"];

    /// The maximum number of distinct label sets of a metric in the guard,
    /// without the labels of [`CARDINALITY_IGNORED_LABELS`].
    /// `cloacina_component_health` has five `state` label sets for each graph
    /// and component that a test loads. The tests share one recorder. In a full
    /// run, the graphs of the CLOACINA-T-1247 test put it over 64.
    fn cardinality_ceiling(metric: &str) -> usize {
        match metric {
            "cloacina_api_request_duration_seconds" | "cloacina_api_requests_total" => 256,
            "cloacina_component_health" => 128,
            _ => 64,
        }
    }

    /// One summary line set for a label block, as the exporter writes it.
    fn summary_lines(metric: &str, labels: &str) -> String {
        let mut out = String::new();
        for quantile in ["0", "0.5", "0.9", "0.95", "0.99", "0.999", "1"] {
            out.push_str(&format!("{metric}{{{labels},quantile=\"{quantile}\"}} 1\n"));
        }
        out.push_str(&format!("{metric}_sum{{{labels}}} 7\n"));
        out.push_str(&format!("{metric}_count{{{labels}}} 7\n"));
        out
    }

    /// CLOACINA-T-1104: 40 tenants and the quantile lines of a summary do not
    /// trip the guard. This is the scrape that failed: the guard counted the two
    /// `kind` values once for each tenant and each quantile.
    #[test]
    fn the_cardinality_guard_counts_the_label_sets_of_one_tenant() {
        let mut text = String::from("# TYPE cloacina_context_size_bytes summary\n");
        for tenant in 0..40 {
            for kind in ["input", "result"] {
                text.push_str(&summary_lines(
                    "cloacina_context_size_bytes",
                    &format!("kind=\"{kind}\",tenant=\"tenant_{tenant}\""),
                ));
            }
        }
        // As the guard counted before: every tenant and every quantile.
        assert_eq!(
            distinct_label_sets(&text, &["le"])["cloacina_context_size_bytes"].len(),
            40 * 2 * 8
        );
        let sets = distinct_label_sets(&text, CARDINALITY_IGNORED_LABELS);
        assert_eq!(sets["cloacina_context_size_bytes"].len(), 2);
        assert!(2 <= cardinality_ceiling("cloacina_context_size_bytes"));
    }

    /// The guard still fails a metric with an unbounded label, alone or next
    /// to `tenant`.
    #[test]
    fn the_cardinality_guard_still_fails_an_unbounded_label() {
        let mut text = String::new();
        for id in 0..100 {
            text.push_str(&format!("cloacina_bad_total{{task_id=\"task-{id}\"}} 1\n"));
            text.push_str(&summary_lines(
                "cloacina_bad_seconds",
                &format!("tenant=\"acme\",task_id=\"task-{id}\""),
            ));
        }
        // A label whose name only starts like an ignored one is counted.
        for id in 0..100 {
            text.push_str(&format!(
                "cloacina_bad_names_total{{tenant_task=\"t{id}\"}} 1\n"
            ));
        }
        let sets = distinct_label_sets(&text, CARDINALITY_IGNORED_LABELS);
        for metric in [
            "cloacina_bad_total",
            "cloacina_bad_seconds",
            "cloacina_bad_names_total",
        ] {
            assert_eq!(sets[metric].len(), 100, "{metric}");
            assert!(sets[metric].len() > cardinality_ceiling(metric), "{metric}");
        }
    }

    /// The distinct label sets of each `cloacina_*` metric in a Prometheus
    /// scrape, with the labels named in `ignored` left out of each set.
    fn distinct_label_sets(
        text: &str,
        ignored: &[&str],
    ) -> std::collections::HashMap<String, std::collections::HashSet<String>> {
        let mut label_sets: std::collections::HashMap<String, std::collections::HashSet<String>> =
            std::collections::HashMap::new();
        for line in text.lines() {
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            // Capture metric name up to '{' or whitespace.
            let name_end = line
                .find('{')
                .or_else(|| line.find(' '))
                .unwrap_or(line.len());
            let name = &line[..name_end];
            // Strip the `_bucket`, `_sum` and `_count` suffixes so all series
            // of one histogram or summary count as the same metric.
            let canonical: &str = if let Some(stripped) = name.strip_suffix("_bucket") {
                stripped
            } else if let Some(stripped) = name.strip_suffix("_sum") {
                stripped
            } else if let Some(stripped) = name.strip_suffix("_count") {
                stripped
            } else {
                name
            };
            if !canonical.starts_with("cloacina_") {
                continue;
            }
            let labels = match (line.find('{'), line.rfind('}')) {
                (Some(a), Some(b)) if b > a => &line[a + 1..b],
                _ => "",
            };
            let canonical_labels: Vec<&str> = labels
                .split(',')
                .map(|kv| kv.trim())
                .filter(|kv| {
                    !kv.is_empty()
                        && !ignored
                            .iter()
                            .any(|name| kv.strip_prefix(name).is_some_and(|r| r.starts_with('=')))
                })
                .collect();
            label_sets
                .entry(canonical.to_string())
                .or_default()
                .insert(canonical_labels.join(","));
        }
        label_sets
    }

    /// The COLLIERY-I-0098 cardinality guard. Each `cloacina_*` metric of the initiative
    /// must stay under a fixed limit of series.
    ///
    /// The test emits each metric as the production code does and scrapes
    /// `/metrics`. It groups the exposition lines by metric name. It checks that
    /// the count of distinct label sets of each metric is below the documented
    /// limit. This catches the fault "a change added a task ID or an event key as
    /// a label". That fault is the reason for the cardinality rules of COLLIERY-I-0098.
    /// The guard accepts the `tenant` label (CLOACINA-T-1024) and does not
    /// count it: see `CARDINALITY_IGNORED_LABELS`.
    #[tokio::test]
    #[serial]
    async fn test_i0099_cardinality_within_ceiling() {
        use std::collections::HashMap;

        let state = test_state().await;

        // Exercise every COLLIERY-I-0098 metric at least once across the full label
        // domain so /metrics reflects realistic cardinality.
        for outcome in ["claimed", "contended", "error", "empty"] {
            metrics::counter!(
                "cloacina_scheduler_claim_attempts_total",
                "outcome" => outcome,
            )
            .increment(1);
        }
        metrics::counter!("cloacina_scheduler_heartbeat_writes_total").increment(1);
        metrics::counter!("cloacina_scheduler_stale_claims_swept_total").increment(1);

        for reason in ["panic", "error", "shutdown_timeout"] {
            metrics::counter!(
                "cloacina_supervisor_restarts_total",
                "graph" => "g0",
                "component" => "reactor",
                "reason" => reason,
            )
            .increment(1);
        }
        for state_label in ["healthy", "degraded", "starting", "stopped", "crashed"] {
            metrics::gauge!(
                "cloacina_component_health",
                "graph" => "g0",
                "component" => "reactor",
                "state" => state_label,
            )
            .set(if state_label == "healthy" { 1.0 } else { 0.0 });
        }

        for kind in ["passthrough", "stream", "polling", "batch"] {
            metrics::counter!(
                "cloacina_accumulator_events_total",
                "graph" => "g0",
                "accumulator" => "acc0",
                "kind" => kind,
            )
            .increment(1);
        }
        metrics::histogram!(
            "cloacina_accumulator_emit_duration_seconds",
            "graph" => "g0",
            "accumulator" => "acc0",
        )
        .record(0.001);
        metrics::gauge!(
            "cloacina_accumulator_buffer_depth",
            "graph" => "g0",
            "accumulator" => "acc0",
        )
        .set(0.0);
        metrics::counter!(
            "cloacina_accumulator_checkpoint_writes_total",
            "graph" => "g0",
            "accumulator" => "acc0",
        )
        .increment(1);

        for strategy in ["when_any", "when_all", "sequential"] {
            metrics::counter!(
                "cloacina_reactor_fires_total",
                "graph" => "g0",
                "reactor" => "r0",
                "strategy" => strategy,
            )
            .increment(1);
        }
        metrics::histogram!(
            "cloacina_reactor_fire_duration_seconds",
            "graph" => "g0",
            "reactor" => "r0",
        )
        .record(0.001);
        metrics::gauge!(
            "cloacina_reactor_cache_age_seconds",
            "graph" => "g0",
            "reactor" => "r0",
            "source" => "src_a",
        )
        .set(1.0);

        for endpoint in ["accumulator", "reactor"] {
            metrics::gauge!(
                "cloacina_ws_connections_active",
                "endpoint" => endpoint,
            )
            .set(1.0);
            for direction in ["in", "out"] {
                metrics::counter!(
                    "cloacina_ws_messages_total",
                    "endpoint" => endpoint,
                    "direction" => direction,
                )
                .increment(1);
            }
        }
        for reason in [
            "ticket_expired",
            "invalid_key",
            "tenant_mismatch",
            "not_authorized",
        ] {
            metrics::counter!(
                "cloacina_ws_auth_failures_total",
                "reason" => reason,
            )
            .increment(1);
        }

        // COLLIERY-I-0107 persist-failure counters — included so the cardinality
        // guard covers them as well.
        for kind in [
            "cache_serialize",
            "dirty_serialize",
            "seq_serialize",
            "save",
        ] {
            metrics::counter!(
                "cloacina_reactor_persist_failures_total",
                "graph" => "g0",
                "reactor" => "r0",
                "kind" => kind,
            )
            .increment(1);
        }
        for kind in ["checkpoint", "boundary", "batch_buffer"] {
            metrics::counter!(
                "cloacina_accumulator_persist_failures_total",
                "graph" => "g0",
                "accumulator" => "acc0",
                "kind" => kind,
            )
            .increment(1);
        }
        // COLLIERY-I-0109 / COR-11: context-merge failure counter — bounded
        // `kind ∈ parse | merge`. Included in the cardinality guard so
        // future additions don't sneak in an unbounded label.
        for kind in ["parse", "merge"] {
            metrics::counter!(
                "cloacina_context_merge_failures_total",
                "kind" => kind,
            )
            .increment(1);
        }
        // COLLIERY-I-0099 / CLOACINA-T-0599: reactor firings counter — labels are
        // `graph | reactor` (typically the same value, derived from the
        // package's reactor name). Bounded by the loaded reactor set,
        // not by request-time data.
        metrics::counter!(
            "cloacina_reactor_firings_total",
            "graph" => "g0",
            "reactor" => "r0",
        )
        .increment(1);
        // COLLIERY-I-0099 / CLOACINA-T-0601: TTL prune counter — unlabeled.
        metrics::counter!("cloacina_reactor_firings_pruned_total").increment(1);

        // Scrape and parse
        let app = build_router(state);
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");
        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let text = String::from_utf8_lossy(&body_bytes);

        // Documented ceilings — per-metric distinct label-set count.
        // Derived from the bounded enum products in COLLIERY-I-0098:
        //   scheduler_claim_attempts_total = 4 outcomes
        //   scheduler_heartbeat_writes_total = 1
        //   scheduler_stale_claims_swept_total = 1
        //   supervisor_restarts_total ≤ 3 reasons × small graph/component fan-out
        //   component_health = 5 states × small graph/component fan-out
        //   accumulator_events_total ≤ 4 kinds × small graph/accumulator fan-out
        //   reactor_fires_total ≤ 3 strategies × small graph/reactor fan-out
        //   ws_connections_active = 2 endpoints
        //   ws_messages_total = 2 endpoints × 2 directions = 4
        //   ws_auth_failures_total = 4 reasons
        //
        // The ceiling below accommodates the per-test cardinality (one
        // graph/reactor/accumulator name) plus a safety margin. Inflated
        // labels (e.g., task ids, event keys) would push any of these
        // metrics far above the ceiling.
        // Count DISTINCT LABEL SETS per canonical metric — not raw series.
        // See `CARDINALITY_IGNORED_LABELS` for the labels left out of a set.
        // Many tests share one process-wide recorder (e.g. the
        // request-duration histogram, which the middleware feeds on every
        // test request), so the count must not depend on which tests ran.
        let label_sets = distinct_label_sets(&text, CARDINALITY_IGNORED_LABELS);
        let series_count: HashMap<&str, usize> = label_sets
            .iter()
            .map(|(k, v)| (k.as_str(), v.len()))
            .collect();

        // Per-metric ceilings. The default stays deliberately tight — most
        // COLLIERY-I-0098 metrics carry a handful of enum-bounded labels and sit far
        // below it, so an unbounded label (task ids, event keys, raw paths)
        // trips the guard loudly. The two API metrics are labelled only by
        // (method, status): both bounded, but their product across the full
        // route surface legitimately exceeds the tight default, so they get a
        // higher (still bounded) ceiling that an unbounded label would blow
        // straight past. COLLIERY-I-0126.
        for (metric, count) in &series_count {
            let ceiling = cardinality_ceiling(metric);
            assert!(
                *count <= ceiling,
                "I-0099 cardinality guard: {} has {} distinct label sets, \
                 exceeds ceiling {}. A new label may be unbounded — check \
                 docs/operations/metrics.md and ensure all labels are \
                 enum-bounded or derived from package metadata.",
                metric,
                count,
                ceiling
            );
        }

        // Sanity: every COLLIERY-I-0098 metric we just emitted should appear in the
        // scrape — if a metric is missing the cardinality assertion was
        // vacuous for it.
        for expected in [
            "cloacina_scheduler_claim_attempts_total",
            "cloacina_scheduler_heartbeat_writes_total",
            "cloacina_scheduler_stale_claims_swept_total",
            "cloacina_supervisor_restarts_total",
            "cloacina_component_health",
            "cloacina_accumulator_events_total",
            "cloacina_accumulator_emit_duration_seconds",
            "cloacina_accumulator_buffer_depth",
            "cloacina_accumulator_checkpoint_writes_total",
            "cloacina_reactor_fires_total",
            "cloacina_reactor_fire_duration_seconds",
            "cloacina_reactor_cache_age_seconds",
            "cloacina_ws_connections_active",
            "cloacina_ws_messages_total",
            "cloacina_ws_auth_failures_total",
            "cloacina_reactor_persist_failures_total",
            "cloacina_accumulator_persist_failures_total",
            "cloacina_context_merge_failures_total",
            "cloacina_reactor_firings_total",
            "cloacina_reactor_firings_pruned_total",
        ] {
            assert!(
                series_count.contains_key(expected),
                "I-0099 metric {} missing from /metrics scrape — \
                 cardinality assertion was vacuous for it. \
                 Series found: {:?}",
                expected,
                series_count.keys().collect::<Vec<_>>()
            );
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_api_request_duration_histogram_emitted() {
        let state = test_state().await;
        let app = build_router(state);

        // Fire a request through the middleware stack so the histogram records.
        let _ = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");

        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");

        let body_bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let text = String::from_utf8_lossy(&body_bytes);

        assert!(
            text.contains("cloacina_api_request_duration_seconds"),
            "Metrics output should include the API request duration histogram. Got:\n{}",
            text
        );
        assert!(
            text.contains("cloacina_api_requests_total"),
            "Metrics output should include the API request counter. Got:\n{}",
            text
        );
    }

    // ── Routing guard ─────────────────────────────────────────────────

    /// Regression test for CLOACINA-T-0557 Bug 1. CLOACINA-T-0449 put each authenticated route
    /// under `/v1/`. But for about 7 months, the test suite sent requests to the
    /// bare paths, and nobody saw it. The suite failed silently, because it had
    /// no Postgres connection. This test asserts that the `/v1/` prefix is
    /// mandatory. A request to the path without the prefix must get the 404
    /// fallback, and no other route.
    #[tokio::test]
    #[serial]
    async fn test_unprefixed_auth_route_returns_404() {
        let state = test_state().await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/auth/keys")
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "/auth/keys (without /v1/ prefix) must 404 — production paths are /v1/-prefixed"
        );
    }

    // ── Auth middleware ───────────────────────────────────────────────

    #[tokio::test]
    #[serial]
    async fn test_auth_no_token_returns_401() {
        let state = test_state().await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/auth/keys")
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body["error"].as_str().unwrap().contains("Authorization"));
    }

    #[tokio::test]
    #[serial]
    async fn test_auth_invalid_token_returns_401() {
        let state = test_state().await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/auth/keys")
            .header("Authorization", "Bearer clk_totally_invalid_key_12345678")
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body["error"].as_str().unwrap().contains("invalid"));
    }

    #[tokio::test]
    #[serial]
    async fn test_auth_valid_token_passes() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/auth/keys")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    #[serial]
    async fn test_auth_malformed_header_returns_401() {
        let state = test_state().await;
        let app = build_router(state);

        // "Basic" instead of "Bearer"
        let req = axum::http::Request::builder()
            .uri("/v1/auth/keys")
            .header("Authorization", "Basic abc123")
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    // ── Key management ───────────────────────────────────────────────

    #[tokio::test]
    #[serial]
    async fn test_create_key_returns_201() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/auth/keys")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"name": "new-test-key", "role": "read"}"#))
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::CREATED);
        assert!(body["key"].as_str().unwrap().starts_with("clk_"));
        assert_eq!(body["name"], "new-test-key");
        assert_eq!(body["permissions"], "read");
        assert_eq!(body["is_admin"], false);
        assert!(body["id"].as_str().is_some());
    }

    /// CLOACINA-T-1055: both key routes refuse a key request with no role with
    /// 400. Before, such a request made an `admin` key. The routes refuse an
    /// unknown role the same way. `agent` is a role that a key can have.
    #[tokio::test]
    #[serial]
    async fn test_create_key_with_no_role_returns_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;

        for (uri, body, want) in [
            (
                "/v1/auth/keys",
                r#"{"name": "no-role"}"#,
                StatusCode::BAD_REQUEST,
            ),
            (
                "/v1/tenants/public/keys",
                r#"{"name": "no-role"}"#,
                StatusCode::BAD_REQUEST,
            ),
            (
                "/v1/tenants/public/keys",
                r#"{"name": "bad-role", "role": "owner"}"#,
                StatusCode::BAD_REQUEST,
            ),
            (
                "/v1/tenants/public/keys",
                r#"{"name": "an-agent", "role": "agent"}"#,
                StatusCode::CREATED,
            ),
        ] {
            let req = axum::http::Request::builder()
                .method("POST")
                .uri(uri)
                .header("Authorization", format!("Bearer {}", token))
                .header("Content-Type", "application/json")
                .body(Body::from(body))
                .unwrap();
            let (status, answer) = send_request(build_router(state.clone()), req).await;
            assert_eq!(status, want, "{uri} {body}: {answer}");
            if want == StatusCode::CREATED {
                assert_eq!(answer["permissions"], "agent");
            } else {
                assert_eq!(answer["code"], "invalid_request");
            }
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_create_key_missing_name_returns_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/auth/keys")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{}"#))
            .unwrap();

        let (status, _) = send_request(app, req).await;
        // A body that is not a key request is refused with 400.
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[serial]
    async fn test_list_keys_returns_list() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/auth/keys")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["items"].as_array().is_some());
        assert!(!body["items"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    #[serial]
    async fn test_revoke_key_valid() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;

        // Create a second key to revoke
        let (_, hash2) = cloacina::security::api_keys::generate_api_key();
        let dal = cloacina::dal::DAL::new(state.database.clone());
        let info2 = dal
            .api_keys()
            .create_key(&hash2, "to-revoke", None, false, "admin")
            .await
            .expect("create key");

        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/auth/keys/{}", info2.id))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "revoked");
    }

    #[tokio::test]
    #[serial]
    async fn test_revoke_key_nonexistent_returns_404() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let fake_id = uuid::Uuid::new_v4();
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/auth/keys/{}", fake_id))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[serial]
    async fn test_revoke_key_invalid_uuid_returns_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri("/v1/auth/keys/not-a-uuid")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    // ── Tenants ──────────────────────────────────────────────────────

    #[tokio::test]
    #[serial]
    async fn test_create_tenant_returns_201() {
        let cleanup = Cleanup::new();
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let name = cleanup.tenant(&format!(
            "test_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        ));
        // CLOACINA-T-0594 / API-01: request body now uses `{name, description?, password?}`.
        let body_json = serde_json::json!({
            "name": name,
            "description": "integration test tenant",
            "password": "testpass123",
        });

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::to_string(&body_json).unwrap()))
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);
        // Response keys reflect the new shape — `name` (the canonical
        // identifier) replaces `schema_name`.
        assert_eq!(body["name"], name);
    }

    /// CLOACINA-T-1035: a second create of one name answers 409. The message
    /// names the tenant and has no SQL text.
    #[tokio::test]
    #[serial]
    async fn test_create_tenant_twice_returns_409_without_sql_text() {
        let cleanup = Cleanup::new();
        let state = test_state().await;
        let token = create_test_api_key(&state).await;

        let name = cleanup.tenant(&format!(
            "test_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        ));
        let body_json = serde_json::json!({ "name": name, "password": "testpass123" });
        let request = || {
            axum::http::Request::builder()
                .method("POST")
                .uri("/v1/tenants")
                .header("Authorization", format!("Bearer {}", token))
                .header("Content-Type", "application/json")
                .body(Body::from(serde_json::to_string(&body_json).unwrap()))
                .unwrap()
        };

        let (status, body) = send_request(build_router(state.clone()), request()).await;
        assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);

        let (status, body) = send_request(build_router(state), request()).await;
        assert_eq!(status, StatusCode::CONFLICT, "body: {:?}", body);
        assert_eq!(body["code"], "tenant_exists");
        let message = body["error"].as_str().unwrap_or_default();
        assert_eq!(message, format!("tenant '{}' already exists", name));
        for sql_word in ["role", "CREATE", "SQL", "Failed to"] {
            assert!(
                !message.contains(sql_word),
                "no SQL text in the answer (body: {body})"
            );
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_list_tenants() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        // CLOACINA-T-0594 / API-03: unified `{items, total}` envelope.
        assert!(
            body["items"].as_array().is_some(),
            "list_tenants must return items envelope; got {:?}",
            body
        );
        assert!(body["total"].as_u64().is_some());
    }

    // ── Agent-capacity limits (CLOACINA-T-0808) ────────────────────────

    /// A god POST sets a tenant exception: 200, with the override and the effective value.
    #[tokio::test]
    #[serial]
    async fn test_set_agent_limit_god_returns_200() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/acme/limits")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"max_agents": 6}"#))
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["effective_limit"], 6);
        assert_eq!(body["tenant_override"], 6);
        assert_eq!(body["default_max_agents"], 4);
    }

    /// A god GET reads the override that the test set: the effective value is the override.
    #[tokio::test]
    #[serial]
    async fn test_get_agent_limit_god_reflects_override() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state.clone());

        // Seed an override.
        let post = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/acme/limits")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"max_agents": 6}"#))
            .unwrap();
        let (status, _) = send_request(app, post).await;
        assert_eq!(status, StatusCode::OK);

        let app = build_router(state);
        let get = axum::http::Request::builder()
            .uri("/v1/tenants/acme/limits")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(app, get).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["effective_limit"], 6);
    }

    /// A god GET on a tenant with no override: the effective value is the
    /// default, and the override is null.
    #[tokio::test]
    #[serial]
    async fn test_get_agent_limit_no_override_uses_default() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/otherco/limits")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["effective_limit"], 4);
        assert!(body["tenant_override"].is_null());
    }

    /// A key of a tenant can read the limit of its OWN tenant: 200.
    #[tokio::test]
    #[serial]
    async fn test_get_agent_limit_own_tenant_key_allowed() {
        let state = test_state().await;
        let token = create_tenant_api_key(&state, "acme", "read").await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/acme/limits")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        // Own-tenant read is permitted (200). The exact effective value is not
        // asserted here: server lib tests share one Postgres DB with no
        // per-test reset, so a prior test may have left an `acme` override.
        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert!(body["effective_limit"].is_number(), "body: {:?}", body);
    }

    /// A key of a tenant can NOT read the limit of a different tenant: 403.
    #[tokio::test]
    #[serial]
    async fn test_get_agent_limit_cross_tenant_key_denied() {
        let state = test_state().await;
        let token = create_tenant_api_key(&state, "acme", "read").await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/otherco/limits")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// Only the god key can set an exception. A tenant key gets 403, also on
    /// its own tenant.
    #[tokio::test]
    #[serial]
    async fn test_set_agent_limit_tenant_key_denied() {
        let state = test_state().await;
        let token = create_tenant_api_key(&state, "acme", "admin").await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/acme/limits")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"max_agents": 6}"#))
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// A god DELETE clears the exception: 200, and the effective value is the default again.
    #[tokio::test]
    #[serial]
    async fn test_delete_agent_limit_god_reverts_to_default() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;

        // Seed an override first.
        let app = build_router(state.clone());
        let post = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/acme/limits")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"max_agents": 6}"#))
            .unwrap();
        let (status, _) = send_request(app, post).await;
        assert_eq!(status, StatusCode::OK);

        let app = build_router(state);
        let del = axum::http::Request::builder()
            .method("DELETE")
            .uri("/v1/tenants/acme/limits")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(app, del).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["effective_limit"], 4);
        assert!(body["tenant_override"].is_null());
    }

    /// No Authorization header → 401 before authz runs.
    #[tokio::test]
    #[serial]
    async fn test_get_agent_limit_no_auth_returns_401() {
        let state = test_state().await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/acme/limits")
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    // ── Agent pools (CLOACINA-T-1021) ────────────────────────────────

    /// One call of a pool route with the god key. Gives the status and the JSON body.
    async fn pool_call(
        state: &AppState,
        token: &str,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {}", token));
        let body = match body {
            Some(json) => {
                req = req.header("Content-Type", "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        send_request(build_router(state.clone()), req.body(body).unwrap()).await
    }

    /// Every tenant has the pool `default`, with no settings stored.
    #[tokio::test]
    #[serial]
    async fn test_pools_list_always_has_default() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
        let (status, body) = pool_call(
            &state,
            &token,
            "GET",
            &format!("/v1/tenants/{tenant}/pools"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["total"], 1);
        assert_eq!(body["items"][0]["pool"], "default");
        assert_eq!(body["items"][0]["settings"], serde_json::json!({}));
    }

    /// PUT stores the settings of a pool. GET and the list show them. A second
    /// PUT replaces them as a whole. DELETE removes the pool when it has 0 agents.
    #[tokio::test]
    #[serial]
    async fn test_pool_put_get_replace_delete() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
        let path = format!("/v1/tenants/{tenant}/pools/big");

        let (status, body) = pool_call(
            &state,
            &token,
            "PUT",
            &path,
            Some(
                r#"{"memory_limit":"32Gi","memory_request":"16Gi","max_concurrency":1,
                    "warm_worker_idle_seconds":600,
                    "service_account_name":"team-data",
                    "service_account_annotations":{"example.com/role":"team-data"},
                    "extra_egress":[{"cidr":"198.51.100.0/24","ports":[{"port":443}]}],
                    "max_agents":2}"#,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["pool"], "big");
        assert_eq!(body["desired_agents"], 2);
        assert_eq!(body["settings"]["memory_limit"], "32Gi");

        let (status, body) = pool_call(&state, &token, "GET", &path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["settings"]["extra_egress"][0]["cidr"],
            "198.51.100.0/24"
        );
        assert_eq!(body["settings"]["warm_worker_idle_seconds"], 600);

        let (_, list) = pool_call(
            &state,
            &token,
            "GET",
            &format!("/v1/tenants/{tenant}/pools"),
            None,
        )
        .await;
        assert_eq!(list["total"], 2);
        assert_eq!(list["items"][0]["pool"], "default");
        assert_eq!(list["items"][1]["pool"], "big");

        // Still set to 2 agents: the removal is refused.
        let (status, body) = pool_call(&state, &token, "DELETE", &path, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "body: {:?}", body);
        assert_eq!(body["code"], "pool_has_agents");

        // A second PUT replaces the settings as a whole.
        let (status, body) =
            pool_call(&state, &token, "PUT", &path, Some(r#"{"max_agents":0}"#)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["settings"], serde_json::json!({"max_agents": 0}));

        let (status, _) = pool_call(&state, &token, "DELETE", &path, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = pool_call(&state, &token, "GET", &path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// A value that Kubernetes refuses gets a 400 at the API, and the API stores nothing.
    #[tokio::test]
    #[serial]
    async fn test_pool_put_rejects_invalid_settings_with_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
        for (pool, body) in [
            ("big", r#"{"memory_limit":"32GB","max_agents":1}"#),
            ("big", r#"{"memory_request":"8Gi","max_agents":1}"#),
            (
                "big",
                r#"{"extra_egress":[{"cidr":"198.51.100.1/24"}],"max_agents":1}"#,
            ),
            ("big", r#"{"memory_limit":"32Gi"}"#),
            (
                "big",
                r#"{"pod_labels":{"cloacina.tenant":"other"},"max_agents":1}"#,
            ),
            ("default", r#"{"max_agents":3}"#),
            ("default", r#"{"warm_worker_idle_seconds":0}"#),
            ("Big_Pool", r#"{"max_agents":1}"#),
        ] {
            let (status, resp) = pool_call(
                &state,
                &token,
                "PUT",
                &format!("/v1/tenants/{tenant}/pools/{pool}"),
                Some(body),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{pool} {body}: {:?}", resp);
            assert_eq!(resp["code"], "invalid_pool_settings");
        }
        let (_, list) = pool_call(
            &state,
            &token,
            "GET",
            &format!("/v1/tenants/{tenant}/pools"),
            None,
        )
        .await;
        assert_eq!(list["total"], 1, "nothing was stored");
    }

    /// The pool `default` takes settings; DELETE clears them and the pool stays.
    #[tokio::test]
    #[serial]
    async fn test_default_pool_settings_set_and_clear() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
        let path = format!("/v1/tenants/{tenant}/pools/default");

        let (status, body) = pool_call(
            &state,
            &token,
            "PUT",
            &path,
            Some(r#"{"max_concurrency":2}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["settings"]["max_concurrency"], 2);

        let (status, _) = pool_call(&state, &token, "DELETE", &path, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, body) = pool_call(&state, &token, "GET", &path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["settings"], serde_json::json!({}));
    }

    /// A tenant key reads the pools of its own tenant. It cannot change them,
    /// and it cannot read the pools of a different tenant.
    #[tokio::test]
    #[serial]
    async fn test_pools_tenant_key_reads_own_and_cannot_write() {
        let state = test_state().await;
        let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
        let token = create_tenant_api_key(&state, &tenant, "admin").await;

        let (status, _) = pool_call(
            &state,
            &token,
            "GET",
            &format!("/v1/tenants/{tenant}/pools"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = pool_call(
            &state,
            &token,
            "PUT",
            &format!("/v1/tenants/{tenant}/pools/big"),
            Some(r#"{"max_agents":1}"#),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _) = pool_call(
            &state,
            &token,
            "DELETE",
            &format!("/v1/tenants/{tenant}/pools/default"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _) = pool_call(
            &state,
            &token,
            "GET",
            "/v1/tenants/some_other_tenant/pools",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    // ── Fleet scaling (desired-count provisioning, CLOACINA-T-0809) ─────
    //
    // The server lib tests share one Postgres DB with no per-test reset, so each
    // test below uses a UNIQUE tenant name (fresh desired_count == 0) and seeds
    // its own effective limit via `agent_limits().set_tenant_limit`.

    /// A tenant-admin key provisions its OWN tenant: 200, and desired_count goes up by 1.
    #[tokio::test]
    #[serial]
    async fn test_fleet_provision_tenant_admin_increments() {
        let state = test_state().await;
        let tenant = "fleet-self-0809";
        // Seed a generous limit so provisioning is under capacity.
        cloacina::dal::DAL::new(state.database.clone())
            .agent_limits()
            .set_tenant_limit(tenant, 5)
            .await
            .expect("seed limit");
        // Start from a known baseline.
        cloacina::dal::DAL::new(state.database.clone())
            .agent_desired()
            .set_desired(tenant, 0)
            .await
            .expect("seed desired");
        let token = create_tenant_api_key(&state, tenant, "admin").await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/tenants/{}/fleet/provision", tenant))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["desired_count"], 1);
        assert_eq!(body["effective_limit"], 5);
        assert_eq!(body["actual_count"], 0);
        assert_eq!(body["default_max_agents"], 4);
    }

    /// A provision past the effective limit gets 409 "at capacity".
    #[tokio::test]
    #[serial]
    async fn test_fleet_provision_at_capacity_returns_409() {
        let state = test_state().await;
        let tenant = "fleet-cap-0809";
        // Low limit of 1 so a single provision saturates capacity.
        cloacina::dal::DAL::new(state.database.clone())
            .agent_limits()
            .set_tenant_limit(tenant, 1)
            .await
            .expect("seed limit");
        cloacina::dal::DAL::new(state.database.clone())
            .agent_desired()
            .set_desired(tenant, 0)
            .await
            .expect("seed desired");
        let token = create_test_api_key(&state).await; // god
        let app = build_router(state.clone());

        // First provision: 0 → 1 (200, now at limit).
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/tenants/{}/fleet/provision", tenant))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["desired_count"], 1);

        // Second provision: at the limit → 409.
        let app = build_router(state);
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/tenants/{}/fleet/provision", tenant))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    /// A deprovision decreases the count, and the count stays at 0 or more.
    #[tokio::test]
    #[serial]
    async fn test_fleet_deprovision_decrements_and_floors() {
        let state = test_state().await;
        let tenant = "fleet-deprov-0809";
        cloacina::dal::DAL::new(state.database.clone())
            .agent_limits()
            .set_tenant_limit(tenant, 5)
            .await
            .expect("seed limit");
        // Start at 1 so the first deprovision lands on 0.
        cloacina::dal::DAL::new(state.database.clone())
            .agent_desired()
            .set_desired(tenant, 1)
            .await
            .expect("seed desired");
        let token = create_test_api_key(&state).await; // god
        let app = build_router(state.clone());

        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/tenants/{}/fleet/deprovision", tenant))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["desired_count"], 0);

        // Deprovision again: already 0, floors at 0 (still 200).
        let app = build_router(state);
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/tenants/{}/fleet/deprovision", tenant))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["desired_count"], 0);
    }

    /// GET fleet gives the full scale view: 200 with all fields.
    #[tokio::test]
    #[serial]
    async fn test_fleet_get_returns_fields() {
        let state = test_state().await;
        let tenant = "fleet-get-0809";
        cloacina::dal::DAL::new(state.database.clone())
            .agent_desired()
            .set_desired(tenant, 2)
            .await
            .expect("seed desired");
        let token = create_tenant_api_key(&state, tenant, "read").await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri(format!("/v1/tenants/{}/fleet", tenant))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["tenant_id"], tenant);
        assert_eq!(body["desired_count"], 2);
        assert_eq!(body["effective_limit"], 4); // no override → default
        assert!(body["actual_count"].is_number());
        assert_eq!(body["default_max_agents"], 4);
    }

    /// A tenant-admin key can NOT provision the fleet of a different tenant: 403.
    #[tokio::test]
    #[serial]
    async fn test_fleet_provision_cross_tenant_denied() {
        let state = test_state().await;
        let token = create_tenant_api_key(&state, "acme", "admin").await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/otherco/fleet/provision")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// A god key can provision the fleet of each tenant: 200.
    #[tokio::test]
    #[serial]
    async fn test_fleet_provision_god_any_tenant() {
        let state = test_state().await;
        let tenant = "fleet-god-0809";
        cloacina::dal::DAL::new(state.database.clone())
            .agent_limits()
            .set_tenant_limit(tenant, 5)
            .await
            .expect("seed limit");
        cloacina::dal::DAL::new(state.database.clone())
            .agent_desired()
            .set_desired(tenant, 0)
            .await
            .expect("seed desired");
        let token = create_test_api_key(&state).await; // god
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/tenants/{}/fleet/provision", tenant))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        assert_eq!(body["desired_count"], 1);
    }

    /// No Authorization header → 401 before authz runs.
    #[tokio::test]
    #[serial]
    async fn test_fleet_no_auth_returns_401() {
        let state = test_state().await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/acme/fleet/provision")
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    // ── Auto-provision on tenant create (CLOACINA-T-0812) ───────────────

    /// The clamp, and the `0` that turns it off: the effective initial count is
    /// `min(initial_agents, default_max_agents)`.
    #[test]
    fn test_initial_desired_count_clamp() {
        use crate::routes::tenants::initial_desired_count;
        // initial under the limit → initial.
        assert_eq!(initial_desired_count(1, 4), 1);
        assert_eq!(initial_desired_count(3, 4), 3);
        // initial over the limit → clamped to the limit.
        assert_eq!(initial_desired_count(10, 4), 4);
        // 0 initial → 0 (auto-provision disabled).
        assert_eq!(initial_desired_count(0, 4), 0);
        // 0 limit → 0 even with a positive initial.
        assert_eq!(initial_desired_count(2, 0), 0);
    }

    /// A tenant create provisions its initial `desired_count`. After
    /// `POST /v1/tenants`, `GET /v1/tenants/{t}/fleet` shows
    /// `desired_count == min(initial_agents, default_max_agents)`. With the
    /// defaults of the test state (initial_agents=1, default_max_agents=4), it is
    /// 1. It needs Postgres, because it makes a real tenant schema. It uses a
    /// unique name and a DELETE at the end: the lib tests share one database with
    /// no reset between tests.
    #[tokio::test]
    #[serial]
    async fn test_create_tenant_auto_provisions_initial_desired() {
        let cleanup = Cleanup::new();
        let state = test_state().await;
        let token = create_test_api_key(&state).await; // god

        let tenant = cleanup.tenant(&format!(
            "test_0812_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        ));

        // Create the tenant.
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", token))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "name": tenant,
                    "password": "testpass123",
                })
                .to_string(),
            ))
            .unwrap();
        let (status, body) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status, StatusCode::CREATED, "create tenant: {:?}", body);

        // GET fleet → desired_count auto-provisioned to the clamped initial (1).
        let req = axum::http::Request::builder()
            .uri(format!("/v1/tenants/{}/fleet", tenant))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status, StatusCode::OK, "get fleet: {:?}", body);
        assert_eq!(
            body["desired_count"],
            crate::routes::tenants::initial_desired_count(
                state.initial_agents,
                state.default_max_agents
            ),
            "fleet view: {:?}",
            body
        );

        // Cleanup: drop schema + user.
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/tenants/{}", tenant))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let _ = send_request(build_router(state.clone()), req).await;
    }

    /// CLOACINA-T-1031: the size of the cache is a warning limit. With a
    /// limit of 2, a third tenant gets its runner, and no runner stops. It needs
    /// Postgres, because it makes real tenant schemas and runners.
    #[tokio::test]
    #[serial]
    async fn test_tenant_runner_cache_keeps_every_runner_above_the_limit() {
        let cleanup = Cleanup::new();
        let mut state = test_state().await;
        let token = create_test_api_key(&state).await;

        // Override the cache with a small cap for this test.
        state.tenant_runners = Arc::new(crate::tenant_runner_cache::TenantRunnerCache::new(
            std::num::NonZeroUsize::new(2).expect("cap=2"),
            runner_config_for_tenant_cache(
                None,
                "default",
                false,
                None,
                None,
                Default::default(),
                Default::default(),
            ),
        ));

        let schema_a = format!(
            "test_lru_a_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        );
        let schema_b = format!(
            "test_lru_b_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        );
        let schema_c = format!(
            "test_lru_c_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        );
        for s in [&schema_a, &schema_b, &schema_c] {
            cleanup.tenant(s);
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/v1/tenants")
                .header("Authorization", format!("Bearer {}", token))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "name": s,
                        "password": "testpass123",
                    })
                    .to_string(),
                ))
                .unwrap();
            let (status, _) = send_request(build_router(state.clone()), req).await;
            assert_eq!(status, StatusCode::CREATED, "create tenant {}", s);
        }

        // Acquire A, then B → cache full (cap=2).
        let db_a = state
            .tenant_databases
            .resolve(&schema_a, &state.database)
            .await
            .expect("resolve A");
        let _ = state
            .tenant_runners
            .get_or_create(&schema_a, db_a)
            .await
            .expect("A");
        let db_b = state
            .tenant_databases
            .resolve(&schema_b, &state.database)
            .await
            .expect("resolve B");
        let _ = state
            .tenant_runners
            .get_or_create(&schema_b, db_b)
            .await
            .expect("B");

        // Acquire C: above the limit, and A and B keep their runners.
        let db_c = state
            .tenant_databases
            .resolve(&schema_c, &state.database)
            .await
            .expect("resolve C");
        let _ = state
            .tenant_runners
            .get_or_create(&schema_c, db_c)
            .await
            .expect("C");
        assert_eq!(
            state.tenant_runners.len().await,
            3,
            "no runner is stopped to stay under the limit"
        );
        assert!(state.tenant_runners.contains(&schema_a).await);

        // Cleanup.
        for s in [&schema_a, &schema_b, &schema_c] {
            let req = axum::http::Request::builder()
                .method("DELETE")
                .uri(format!("/v1/tenants/{}", s))
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap();
            let _ = send_request(build_router(state.clone()), req).await;
        }
    }

    // ── CLOACINA-T-1016: agent fetch routes read the caller's tenant ────

    /// One seeded package for the agent fetch tests: its digest and the bytes
    /// each route must return for it.
    struct SeededFetchPackage {
        digest: String,
        package_name: String,
        registry_id: uuid::Uuid,
        artifact: Vec<u8>,
        source: Vec<u8>,
        provider: Vec<u8>,
    }

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{:02x}", b)).collect()
    }

    /// Writes a built package with a source archive, a compiled artifact and
    /// one provider in the package. It writes into the schema of `db`. The rows
    /// have the shape of a tenant schema (`tenant_id` NULL). It marks the package
    /// row superseded, so that no reconciler tries to load the placeholder bytes.
    /// The lookups by digest do not filter on this mark.
    async fn seed_fetch_package(
        db: &cloacina::database::Database,
        label: &str,
    ) -> SeededFetchPackage {
        let seeded = SeededFetchPackage {
            digest: format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            ),
            package_name: format!("t1016_{}_{}", label, uuid::Uuid::new_v4().simple()),
            registry_id: uuid::Uuid::new_v4(),
            artifact: format!("artifact-of-{}", label).into_bytes(),
            source: format!("source-of-{}", label).into_bytes(),
            provider: format!("provider-of-{}", label).into_bytes(),
        };

        let sql = format!(
            "INSERT INTO workflow_registry (id, data) \
                 VALUES ('{rid}', decode('{source}', 'hex')); \
             INSERT INTO workflow_packages \
                 (id, registry_id, package_name, version, metadata, storage_type, \
                  content_hash, superseded, compiled_data, build_status, compiled_at) \
                 VALUES (gen_random_uuid(), '{rid}', '{name}', '1.0.0', '{{}}', 'database', \
                         '{digest}', true, decode('{artifact}', 'hex'), 'success', \
                         CURRENT_TIMESTAMP);",
            rid = seeded.registry_id,
            source = to_hex(&seeded.source),
            name = seeded.package_name,
            digest = seeded.digest,
            artifact = to_hex(&seeded.artifact),
        );
        db.get_postgres_connection()
            .await
            .expect("connection")
            .interact(move |conn| {
                use diesel::connection::SimpleConnection;
                conn.batch_execute(&sql)
            })
            .await
            .expect("interact")
            .expect("seed package rows");

        cloacina::dal::DAL::new(db.clone())
            .workflow_packages()
            .upsert_provider(
                &seeded.package_name,
                "1.0.0",
                None,
                "t1016_provider",
                "1.0.0",
                &seeded.digest,
                seeded.provider.clone(),
                "wasm",
                None,
            )
            .await
            .expect("seed provider row");

        seeded
    }

    /// Removes what [`seed_fetch_package`] wrote. Only the public schema needs
    /// this: the rows of a tenant go with its schema.
    async fn remove_fetch_package(db: &cloacina::database::Database, seeded: &SeededFetchPackage) {
        let sql = format!(
            "DELETE FROM package_providers WHERE package_name = '{name}'; \
             DELETE FROM workflow_registry WHERE id = '{rid}';",
            name = seeded.package_name,
            rid = seeded.registry_id,
        );
        if let Ok(conn) = db.get_postgres_connection().await {
            let _ = conn
                .interact(move |conn| {
                    use diesel::connection::SimpleConnection;
                    conn.batch_execute(&sql)
                })
                .await;
        }
    }

    /// Sends GET `uri` with `token`, and gives the status and the raw body.
    async fn agent_get(state: &AppState, token: &str, uri: &str) -> (StatusCode, Vec<u8>) {
        let response = build_router(state.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .header("Authorization", format!("Bearer {}", token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes()
            .to_vec();
        (status, body)
    }

    /// Two tenants and the public schema, each with one package, and an `agent`
    /// key of each tenant and of `public`.
    struct FetchTenants {
        state: AppState,
        admin_token: String,
        schema_a: String,
        schema_b: String,
        key_a: String,
        key_b: String,
        key_public: String,
        pkg_a: SeededFetchPackage,
        pkg_b: SeededFetchPackage,
        pkg_public: SeededFetchPackage,
        /// Last: it drops the two tenants after the state's connections.
        _cleanup: Cleanup,
    }

    async fn setup_fetch_tenants() -> FetchTenants {
        let cleanup = Cleanup::new();
        let state = test_state().await;
        let admin_token = create_test_api_key(&state).await;

        let schema_a = cleanup.tenant(&format!("test_t1016_a_{}", uuid::Uuid::new_v4().simple()));
        let schema_b = cleanup.tenant(&format!("test_t1016_b_{}", uuid::Uuid::new_v4().simple()));
        for s in [&schema_a, &schema_b] {
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/v1/tenants")
                .header("Authorization", format!("Bearer {}", admin_token))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "name": s, "password": "testpass123" }).to_string(),
                ))
                .unwrap();
            let (status, _) = send_request(build_router(state.clone()), req).await;
            assert_eq!(status, StatusCode::CREATED, "create tenant {}", s);
        }

        let db_a = state
            .tenant_databases
            .resolve(&schema_a, &state.database)
            .await
            .expect("resolve tenant A");
        let db_b = state
            .tenant_databases
            .resolve(&schema_b, &state.database)
            .await
            .expect("resolve tenant B");
        let pkg_a = seed_fetch_package(&db_a, "a").await;
        let pkg_b = seed_fetch_package(&db_b, "b").await;
        let pkg_public = seed_fetch_package(&state.database, "public").await;

        // The fetch routes ask `agent.act`: only a key of role `agent` holds
        // it (CLOACINA-T-1055).
        let key_a = create_tenant_api_key(&state, &schema_a, "agent").await;
        let key_b = create_tenant_api_key(&state, &schema_b, "agent").await;
        let key_public = create_tenant_api_key(&state, "public", "agent").await;

        FetchTenants {
            state,
            admin_token,
            schema_a,
            schema_b,
            key_a,
            key_b,
            key_public,
            pkg_a,
            pkg_b,
            pkg_public,
            _cleanup: cleanup,
        }
    }

    async fn teardown_fetch_tenants(t: FetchTenants) {
        remove_fetch_package(&t.state.database, &t.pkg_public).await;
        for s in [&t.schema_a, &t.schema_b] {
            let req = axum::http::Request::builder()
                .method("DELETE")
                .uri(format!("/v1/tenants/{}", s))
                .header("Authorization", format!("Bearer {}", t.admin_token))
                .body(Body::empty())
                .unwrap();
            let _ = send_request(build_router(t.state.clone()), req).await;
        }
    }

    const AGENT_FETCH_ROUTES: [&str; 3] = ["artifact", "source", "providers"];

    /// CLOACINA-T-1016: a key of tenant A gets 404 for a digest of tenant B and
    /// for a digest of public. This holds on the artifact, source and providers
    /// routes.
    #[tokio::test]
    #[serial]
    async fn agent_fetch_routes_hide_other_tenants_digests() {
        let t = setup_fetch_tenants().await;

        for route in AGENT_FETCH_ROUTES {
            for (owner, digest) in [
                ("tenant B", &t.pkg_b.digest),
                ("public", &t.pkg_public.digest),
            ] {
                let (status, body) = agent_get(
                    &t.state,
                    &t.key_a,
                    &format!("/v1/agent/{}/{}", route, digest),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::NOT_FOUND,
                    "{} route: a key of tenant A must not see a digest of {}: {}",
                    route,
                    owner,
                    String::from_utf8_lossy(&body)
                );
            }
            // The other direction: tenant B cannot see tenant A.
            let (status, _) = agent_get(
                &t.state,
                &t.key_b,
                &format!("/v1/agent/{}/{}", route, t.pkg_a.digest),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{} route: a key of tenant B must not see a digest of tenant A",
                route
            );
        }

        teardown_fetch_tenants(t).await;
    }

    /// CLOACINA-T-1016: a key of a named tenant gets its own package on all
    /// three routes. Before the fix, the source and providers routes read the
    /// admin schema. Thus an agent could not fetch the Python package of a named
    /// tenant. An agent key of the `public` tenant reads the public schema. The
    /// platform admin key is not an agent (CLOACINA-T-1055): 403.
    #[tokio::test]
    #[serial]
    async fn agent_fetch_routes_serve_the_callers_own_tenant() {
        use base64::Engine as _;
        let t = setup_fetch_tenants().await;

        for (who, key, pkg) in [
            ("tenant A", &t.key_a, &t.pkg_a),
            ("tenant B", &t.key_b, &t.pkg_b),
            ("public", &t.key_public, &t.pkg_public),
        ] {
            let (status, body) =
                agent_get(&t.state, key, &format!("/v1/agent/artifact/{}", pkg.digest)).await;
            assert_eq!(status, StatusCode::OK, "{}: artifact", who);
            assert_eq!(body, pkg.artifact, "{}: artifact bytes", who);

            let (status, body) =
                agent_get(&t.state, key, &format!("/v1/agent/source/{}", pkg.digest)).await;
            assert_eq!(status, StatusCode::OK, "{}: source", who);
            assert_eq!(body, pkg.source, "{}: source bytes", who);

            let (status, body) = agent_get(
                &t.state,
                key,
                &format!("/v1/agent/providers/{}", pkg.digest),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{}: providers", who);
            let json: serde_json::Value = serde_json::from_slice(&body).expect("providers json");
            let providers = json["providers"].as_array().expect("providers array");
            assert_eq!(providers.len(), 1, "{}: one provider", who);
            assert_eq!(providers[0]["name"], "t1016_provider");
            assert_eq!(
                providers[0]["data"],
                base64::engine::general_purpose::STANDARD.encode(&pkg.provider),
                "{}: provider bytes",
                who
            );
        }

        // A key of the `public` tenant reads the admin schema only: a
        // tenant's digest is not there.
        let (status, _) = agent_get(
            &t.state,
            &t.key_public,
            &format!("/v1/agent/source/{}", t.pkg_a.digest),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // The platform admin flag does not grant `agent.act`, and neither
        // does a tenant's `read` key: no fetch, on any of the three routes.
        let reader = create_tenant_api_key(&t.state, &t.schema_a, "read").await;
        for route in AGENT_FETCH_ROUTES {
            for (who, key, digest) in [
                ("platform admin", &t.admin_token, &t.pkg_public.digest),
                ("read key of tenant A", &reader, &t.pkg_a.digest),
            ] {
                let (status, _) =
                    agent_get(&t.state, key, &format!("/v1/agent/{}/{}", route, digest)).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{}: {}", who, route);
            }
        }

        teardown_fetch_tenants(t).await;
    }

    /// The `x-build-target-triple` header of an artifact fetch, and its status.
    async fn artifact_target_header(
        state: &AppState,
        token: &str,
        digest: &str,
    ) -> (StatusCode, Option<String>) {
        let response = build_router(state.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri(format!("/v1/agent/artifact/{}", digest))
                    .header("Authorization", format!("Bearer {}", token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request failed");
        let target = response
            .headers()
            .get("x-build-target-triple")
            .map(|v| v.to_str().expect("ascii header").to_string());
        (response.status(), target)
    }

    /// CLOACINA-T-1254: the `x-build-target-triple` header of
    /// `GET /v1/agent/artifact/{digest}` names the target of the build that the
    /// route serves. For the primary build, it is the target in the metadata
    /// document of the build (CLOACINA-T-1201). For a per-target build, it is the
    /// target of that build. Both targets are not the target of the server.
    #[tokio::test]
    #[serial]
    async fn agent_artifact_header_names_the_builds_target() {
        let t = setup_fetch_tenants().await;
        let host = cloacina::fleet::host_target_triple();
        let (primary_target, other_target) = if host == "riscv64-linux" {
            ("s390x-linux", "powerpc64-linux")
        } else {
            ("riscv64-linux", "s390x-linux")
        };
        let db_a = t
            .state
            .tenant_databases
            .resolve(&t.schema_a, &t.state.database)
            .await
            .expect("resolve tenant A");

        // A build written before CLOACINA-T-1201 records no target: the server's.
        let (status, target) = artifact_target_header(&t.state, &t.key_a, &t.pkg_a.digest).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(target.as_deref(), Some(host.as_str()));

        // The primary build of another target.
        let document = serde_json::json!({ "target_triple": primary_target }).to_string();
        let sql = format!(
            "UPDATE workflow_packages SET metadata_document = '{doc}' \
             WHERE content_hash = '{digest}';",
            doc = document,
            digest = t.pkg_a.digest,
        );
        db_a.get_postgres_connection()
            .await
            .expect("connection")
            .interact(move |conn| {
                use diesel::connection::SimpleConnection;
                conn.batch_execute(&sql)
            })
            .await
            .expect("interact")
            .expect("set the metadata document");
        let (status, target) = artifact_target_header(&t.state, &t.key_a, &t.pkg_a.digest).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            target.as_deref(),
            Some(primary_target),
            "the header names the primary build's target, not the server's"
        );

        // A per-target build of a third target.
        let per_target_digest = format!("{}-{}", t.pkg_a.digest, other_target);
        cloacina::dal::DAL::new(db_a.clone())
            .workflow_packages()
            .upsert_artifact(
                &t.pkg_a.package_name,
                "1.0.0",
                None,
                other_target,
                &per_target_digest,
                b"per-target-library".to_vec(),
            )
            .await
            .expect("seed per-target artifact");
        let (status, target) = artifact_target_header(&t.state, &t.key_a, &per_target_digest).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            target.as_deref(),
            Some(other_target),
            "the header names the per-target build's target"
        );

        teardown_fetch_tenants(t).await;
    }

    /// CLOACINA-T-0581: a second `remove_tenant` on the same tenant is safe. The
    /// first call drops the schema. The second call finds no runner or database
    /// to evict, and `DROP SCHEMA IF EXISTS` does nothing. Both calls succeed.
    #[tokio::test]
    #[serial]
    async fn test_remove_tenant_idempotent_retry() {
        let cleanup = Cleanup::new();
        let state = test_state().await;
        let token = create_test_api_key(&state).await;

        let schema = cleanup.tenant(&format!(
            "test_idem_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        ));

        // Create.
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", token))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "name": schema,
                    "password": "testpass123",
                })
                .to_string(),
            ))
            .unwrap();
        let (status, _) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status, StatusCode::CREATED);

        // First delete.
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/tenants/{}", schema))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status_1, body_1) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status_1, StatusCode::OK);
        assert_eq!(body_1["status"], "removed");

        // Second delete (idempotent).
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/tenants/{}", schema))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status_2, body_2) = send_request(build_router(state.clone()), req).await;
        assert_eq!(
            status_2,
            StatusCode::OK,
            "idempotent retry must succeed: {body_2:?}"
        );
        assert_eq!(body_2["status"], "removed");
        // Step counts: no runner, no cached DB.
        assert_eq!(body_2["runner_evicted"], false);
        assert_eq!(body_2["db_cache_evicted"], false);
    }

    /// CLOACINA-T-0580: two tenant runners from the `TenantRunnerCache` share
    /// the same `Arc<Runtime>` allocation. Thus each tenant does not get a copy
    /// of the inventory. It needs a live Postgres, with the admin schema and the
    /// tenant schemas that `create_tenant` makes.
    #[tokio::test]
    #[serial]
    async fn test_tenant_runners_share_inventory_arc() {
        let cleanup = Cleanup::new();
        let state = test_state().await;
        let token = create_test_api_key(&state).await;

        // Create two distinct tenant schemas.
        let schema_a = cleanup.tenant(&format!(
            "test_arc_a_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        ));
        let schema_b = cleanup.tenant(&format!(
            "test_arc_b_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        ));
        for s in [&schema_a, &schema_b] {
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/v1/tenants")
                .header("Authorization", format!("Bearer {}", token))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "name": s,
                        "password": "testpass123",
                    })
                    .to_string(),
                ))
                .unwrap();
            let (status, _body) = send_request(build_router(state.clone()), req).await;
            assert_eq!(
                status,
                StatusCode::CREATED,
                "create tenant {} should succeed",
                s
            );
        }

        // Construct runners for both tenants via the cache.
        let db_a = state
            .tenant_databases
            .resolve(&schema_a, &state.database)
            .await
            .expect("resolve A");
        let db_b = state
            .tenant_databases
            .resolve(&schema_b, &state.database)
            .await
            .expect("resolve B");
        let runner_a = state
            .tenant_runners
            .get_or_create(&schema_a, db_a)
            .await
            .expect("runner A");
        let runner_b = state
            .tenant_runners
            .get_or_create(&schema_b, db_b)
            .await
            .expect("runner B");

        // Each runner's `Runtime` handle must be a VIEW over the cache's
        // shared registries — same allocation underneath, so inventory is not
        // duplicated per tenant. CLOACINA-T-0924: it is no longer the same
        // `Arc<Runtime>`, because each runner binds the handle to its own
        // tenant; `shares_registries_with` is the honest identity check.
        let cache_rt = state.tenant_runners.shared_runtime();
        assert!(
            cache_rt.shares_registries_with(&runner_a.runtime()),
            "runner A's Runtime must share the cache's shared_runtime registries"
        );
        assert!(
            cache_rt.shares_registries_with(&runner_b.runtime()),
            "runner B's Runtime must share the cache's shared_runtime registries"
        );
        // Transitively, both runners share one registry allocation…
        assert!(
            runner_a
                .runtime()
                .shares_registries_with(&runner_b.runtime()),
            "two tenant runners must share the same Runtime registries (inventory not duplicated)"
        );
        // …but are scoped to DIFFERENT tenants, which is what stops two
        // tenants' same-named workflows/graphs/reactors colliding in-process
        // (CLOACINA-T-0924).
        assert_eq!(runner_a.runtime().tenant_id(), Some(schema_a.as_str()));
        assert_eq!(runner_b.runtime().tenant_id(), Some(schema_b.as_str()));
        assert_ne!(
            runner_a.runtime().tenant_id(),
            runner_b.runtime().tenant_id()
        );

        // Clean up: drop both tenants.
        for s in [&schema_a, &schema_b] {
            let req = axum::http::Request::builder()
                .method("DELETE")
                .uri(format!("/v1/tenants/{}", s))
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap();
            let _ = send_request(build_router(state.clone()), req).await;
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_remove_tenant_nonexistent_succeeds() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri("/v1/tenants/nonexistent_schema_xyz")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        // DROP SCHEMA IF EXISTS is idempotent — succeeds even if schema doesn't exist
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "removed");
    }

    #[tokio::test]
    #[serial]
    async fn test_create_then_delete_tenant() {
        let cleanup = Cleanup::new();
        let state = test_state().await;
        let token = create_test_api_key(&state).await;

        let schema = cleanup.tenant(&format!(
            "test_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        ));
        let body_json = serde_json::json!({
            "name": schema,
            "password": "testpass123",
        });

        // Create
        let app = build_router(state.clone());
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::to_string(&body_json).unwrap()))
            .unwrap();
        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::CREATED);

        // Delete
        let app = build_router(state);
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/tenants/{}", schema))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "removed");
    }

    #[tokio::test]
    #[serial]
    async fn test_create_tenant_missing_fields_returns_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        // Missing required name: 400 in the envelope (CLOACINA-T-1240).
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{}"#))
            .unwrap();
        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "invalid_request");
    }

    // ── Workflows ────────────────────────────────────────────────────

    #[tokio::test]
    #[serial]
    async fn test_list_workflows_returns_list() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["items"].as_array().is_some());
    }

    #[tokio::test]
    #[serial]
    async fn test_get_workflow_nonexistent_returns_404() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/public/workflows/nonexistent_workflow")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[serial]
    async fn test_upload_workflow_empty_file_returns_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        // Build a multipart body with an empty file
        let boundary = "----testboundary";
        let multipart_body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.cloacina\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n--{boundary}--\r\n"
        );

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(multipart_body))
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {:?}", body);
    }

    #[tokio::test]
    #[serial]
    async fn test_upload_workflow_no_file_field_returns_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        // Multipart body with wrong field name
        let boundary = "----testboundary";
        let multipart_body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"data\"; filename=\"test.txt\"\r\nContent-Type: application/octet-stream\r\n\r\nsome data\r\n--{boundary}--\r\n"
        );

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(multipart_body))
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {:?}", body);
    }

    /// The path of a test fixture, in the `test-fixtures` folder of this crate.
    fn fixture_path(name: &str) -> std::path::PathBuf {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        std::path::PathBuf::from(manifest_dir)
            .join("test-fixtures")
            .join(name)
    }

    /// Builds a multipart request body with a file field.
    fn multipart_file_body(data: &[u8]) -> (String, Vec<u8>) {
        multipart_upload_body(data, None)
    }

    /// Builds a multipart request body with a file field. When the caller gives
    /// a signature, it also adds the `signature` field of a signed upload
    /// (CLOACINA-T-1062).
    fn multipart_upload_body(data: &[u8], signature: Option<&str>) -> (String, Vec<u8>) {
        let boundary = "----TestBoundary9876543210";
        let mut body = Vec::new();
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"pkg.cloacina\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .unwrap();
        body.extend_from_slice(data);
        if let Some(signature) = signature {
            write!(
                body,
                "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"signature\"\r\n\r\n{signature}"
            )
            .unwrap();
        }
        write!(body, "\r\n--{boundary}--\r\n").unwrap();
        (boundary.to_string(), body)
    }

    /// Deletes a workflow by name and version, if it exists. Tests use it to
    /// clean up, so that they can run again.
    async fn delete_workflow_if_exists(state: &AppState, token: &str, name: &str, version: &str) {
        let app = build_router(state.clone());
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/tenants/public/workflows/{}/{}", name, version))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        // Ignore result — may 404 on first run
        let _ = app.oneshot(req).await;
    }

    #[tokio::test]
    #[serial]
    async fn test_upload_valid_python_workflow_returns_201() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;

        // Clean up from any prior run
        delete_workflow_if_exists(&state, &token, "test-fixture-python", "1.0.0").await;

        let app = build_router(state);
        let package_data = std::fs::read(fixture_path("python-workflow.cloacina"))
            .expect("fixture file not found");
        let (boundary, body_bytes) = multipart_file_body(&package_data);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(body_bytes))
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);
        assert!(body["package_id"].as_str().is_some());
    }

    #[tokio::test]
    #[serial]
    async fn test_upload_valid_rust_workflow_returns_201() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;

        // Clean up from any prior run
        delete_workflow_if_exists(&state, &token, "test-fixture-rust", "1.0.0").await;

        let app = build_router(state);
        let package_data =
            std::fs::read(fixture_path("rust-workflow.cloacina")).expect("fixture file not found");
        let (boundary, body_bytes) = multipart_file_body(&package_data);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(body_bytes))
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);
        assert!(body["package_id"].as_str().is_some());
    }

    /// CLOACINA-T-1018: the versions list and the activation route. No
    /// compiler runs in this lane, so nothing builds the uploaded version. The
    /// list shows it, and the activation refuses a version with no build.
    #[tokio::test]
    #[serial]
    async fn test_workflow_versions_list_and_activate() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let call = |method: &'static str, uri: String| {
            let (state, token) = (state.clone(), token.clone());
            async move {
                let req = axum::http::Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("Authorization", format!("Bearer {}", token))
                    .body(Body::empty())
                    .unwrap();
                send_request(build_router(state), req).await
            }
        };

        let package_data = std::fs::read(fixture_path("python-workflow.cloacina"))
            .expect("fixture file not found");
        let (boundary, body_bytes) = multipart_file_body(&package_data);
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(body_bytes))
            .unwrap();
        let (status, body) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);

        let base = "/v1/tenants/public/workflows/test-fixture-python/versions";
        let (status, body) = call("GET", base.to_string()).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);
        let items = body["items"].as_array().expect("items");
        let row = items
            .iter()
            .find(|v| v["version"] == "1.0.0")
            .expect("the uploaded version is listed");
        assert_eq!(row["package_name"], "test-fixture-python");
        let active = items.iter().filter(|v| v["active"] == true).count();
        assert!(active <= 1, "at most one active version: {:?}", items);

        // A version with no successful build cannot be made active.
        if row["build_status"] != "success" {
            let (status, body) = call("POST", format!("{base}/1.0.0/activate")).await;
            assert_eq!(status, StatusCode::CONFLICT, "body: {:?}", body);
        }
        let (status, _) = call("POST", format!("{base}/9.9.9/activate")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(
            "GET",
            "/v1/tenants/public/workflows/no-such-package/versions".to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// CLOACINA-T-1509: the versions list by a name that is not a package
    /// name. A workflow name gets an error that names the package that holds
    /// the workflow. An unknown name gets an error that says no package or
    /// workflow has that name. A package name works as before.
    #[tokio::test]
    #[serial]
    async fn test_workflow_versions_by_workflow_name_names_the_package() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let call = |uri: String| {
            let (state, token) = (state.clone(), token.clone());
            async move {
                let req = axum::http::Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header("Authorization", format!("Bearer {}", token))
                    .body(Body::empty())
                    .unwrap();
                send_request(build_router(state), req).await
            }
        };

        // Package `test-fixture-python` holds workflow `test_fixture_python`.
        let package_data = std::fs::read(fixture_path("python-workflow.cloacina"))
            .expect("fixture file not found");
        let (boundary, body_bytes) = multipart_file_body(&package_data);
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(body_bytes))
            .unwrap();
        let (status, body) = send_request(build_router(state.clone()), req).await;
        assert!(
            status == StatusCode::CREATED || status == StatusCode::CONFLICT,
            "status {status}, body: {body:?}"
        );

        // The package name works as before.
        let (status, body) =
            call("/v1/tenants/public/workflows/test-fixture-python/versions".to_string()).await;
        assert_eq!(status, StatusCode::OK, "body: {:?}", body);

        // The workflow name: the error names the package.
        let (status, body) =
            call("/v1/tenants/public/workflows/test_fixture_python/versions".to_string()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "body: {:?}", body);
        assert_eq!(body["code"], "workflow_not_found", "body: {:?}", body);
        let message = body["error"].as_str().expect("error message");
        assert!(
            message.contains("'test-fixture-python'") && message.contains("test_fixture_python"),
            "the error names the package of the workflow: {message}"
        );

        // An unknown name: neither a package nor a workflow.
        let (status, body) =
            call("/v1/tenants/public/workflows/no-such-name-1509/versions".to_string()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "body: {:?}", body);
        assert_eq!(body["code"], "workflow_not_found", "body: {:?}", body);
        let message = body["error"].as_str().expect("error message");
        assert!(
            message.contains("no package or workflow named 'no-such-name-1509'"),
            "the error says no package or workflow has the name: {message}"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_upload_corrupt_package_returns_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let (boundary, body_bytes) = multipart_file_body(b"this is not a valid bzip2 archive");

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(body_bytes))
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {:?}", body);
    }

    // ── Executions ───────────────────────────────────────────────────

    #[tokio::test]
    #[serial]
    async fn test_list_executions_returns_list() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/public/executions")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["items"].as_array().is_some());
    }

    #[tokio::test]
    #[serial]
    async fn test_get_execution_invalid_uuid_returns_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/public/executions/not-a-uuid")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[serial]
    async fn test_get_execution_nonexistent_returns_404() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let fake_id = uuid::Uuid::new_v4();
        let req = axum::http::Request::builder()
            .uri(format!("/v1/tenants/public/executions/{}", fake_id))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[serial]
    async fn test_get_execution_events_invalid_uuid_returns_400() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/public/executions/not-a-uuid/events")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[serial]
    async fn test_execute_nonexistent_workflow_returns_error() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows/nonexistent_wf/execute")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"context": {}}"#))
            .unwrap();

        // CLOACINA-T-1312: a name that is neither loaded nor registered is a
        // 404, after the load the request asks for finds nothing.
        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["code"], "workflow_not_found", "{body}");
    }

    #[tokio::test]
    #[serial]
    async fn test_get_execution_events_valid_uuid_no_events() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        // Valid UUID format but no matching execution — should return
        // an empty events list (the DAL returns Ok([]) for missing executions)
        let fake_id = uuid::Uuid::new_v4();
        let req = axum::http::Request::builder()
            .uri(format!("/v1/tenants/public/executions/{}/events", fake_id))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["events"].as_array().is_some());
        assert!(body["events"].as_array().unwrap().is_empty());
    }

    // ── Instances ────────────────────────────────────────────────────

    /// CLOACINA-T-1020: the test makes an instance with a catch-up policy and
    /// a limit on active executions. Both come back in the summary. A wrong value,
    /// or an option with no cron, gets a 400.
    #[tokio::test]
    #[serial]
    async fn test_create_instance_with_schedule_options() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let workflow = format!("t1020_wf_{}", uuid::Uuid::new_v4().simple());
        let post = |body: serde_json::Value| {
            axum::http::Request::builder()
                .method("POST")
                .uri(format!("/v1/tenants/public/workflows/{workflow}/instances"))
                .header("Authorization", format!("Bearer {}", token))
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        };

        let (status, body) = send_request(
            build_router(state.clone()),
            post(serde_json::json!({
                "instance_name": "history",
                "cron": "0 * * * *",
                "catchup_policy": "run_all",
                "max_active_runs": 4,
                "enabled": false,
            })),
        )
        .await;
        assert!(status.is_success(), "create failed: {status} {body}");
        assert_eq!(body["catchup_policy"], "run_all");
        assert_eq!(body["max_active_runs"], 4);

        let (status, body) = send_request(
            build_router(state.clone()),
            post(serde_json::json!({
                "instance_name": "plain",
                "cron": "0 * * * *",
                "enabled": false,
            })),
        )
        .await;
        assert!(status.is_success(), "create failed: {status} {body}");
        assert_eq!(body["catchup_policy"], "skip");
        assert!(body.get("max_active_runs").is_none());

        for bad in [
            serde_json::json!({"instance_name": "a", "cron": "0 * * * *", "catchup_policy": "all"}),
            serde_json::json!({"instance_name": "b", "cron": "0 * * * *", "max_active_runs": 0}),
            serde_json::json!({"instance_name": "c", "catchup_policy": "run_all"}),
            serde_json::json!({"instance_name": "d", "max_active_runs": 2}),
        ] {
            let (status, body) = send_request(build_router(state.clone()), post(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["code"], "invalid_schedule_options", "{body}");
        }

        // Leave no schedule behind in the shared test database.
        for instance in ["history", "plain"] {
            let req = axum::http::Request::builder()
                .method("DELETE")
                .uri(format!(
                    "/v1/tenants/public/workflows/{workflow}/instances/{instance}"
                ))
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap();
            let (status, body) = send_request(build_router(state.clone()), req).await;
            assert!(status.is_success(), "delete failed: {status} {body}");
        }
    }

    // ── Triggers ─────────────────────────────────────────────────────

    #[tokio::test]
    #[serial]
    async fn test_list_triggers_returns_list() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/public/triggers")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["items"].as_array().is_some());
    }

    #[tokio::test]
    #[serial]
    async fn test_get_trigger_nonexistent_returns_404() {
        let state = test_state().await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/v1/tenants/public/triggers/nonexistent_trigger")
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send_request(app, req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // ── Fallback / 404 ──────────────────────────────────────────────

    #[tokio::test]
    #[serial]
    async fn test_unknown_route_returns_404() {
        let state = test_state().await;
        let app = build_router(state);

        let req = axum::http::Request::builder()
            .uri("/nonexistent/route")
            .body(Body::empty())
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "no route matches this request");
    }

    // ── Signature contract tests (COLLIERY-I-0102 / CLOACINA-T-0570) ─────────────────
    //
    // These exercise the full upload-route verification gate end-to-end:
    // a signed payload must pass the gate; an unsigned payload must be
    // rejected with `signature_required`. The signature is the `signature`
    // field of the upload (CLOACINA-T-1062). They depend on TEST_DB_URL
    // being reachable (same constraint as the rest of this test module)
    // and use random per-test org_ids to stay isolated.

    #[tokio::test]
    #[serial]
    async fn test_upload_unsigned_with_require_signatures_returns_403() {
        let org_id = cloacina::UniversalUuid::new_v4();
        let state = test_state_with_signature_required(org_id).await;
        let token = create_test_api_key(&state).await;
        let app = build_router(state);

        let pkg_bytes = b"unsigned bogus package bytes";
        let (boundary, body) = multipart_file_body(pkg_bytes);

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(body))
            .unwrap();

        let (status, body) = send_request(app, req).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "expected 403 from verification gate; body: {:?}",
            body
        );
        let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
        assert_eq!(
            code, "signature_required",
            "expected signature_required code; got: {} body: {:?}",
            code, body
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_upload_signed_with_require_signatures_passes_verification() {
        use cloacina::dal::DAL;
        use cloacina::security::{DbKeyManager, DbPackageSigner, KeyManager, PackageSigner};
        use std::io::Write as _;
        use tempfile::NamedTempFile;

        let org_id = cloacina::UniversalUuid::new_v4();
        let state = test_state_with_signature_required(org_id).await;
        let token = create_test_api_key(&state).await;

        // Provision a signing key for the test org and self-trust it so the
        // verifier accepts signatures from this key.
        let dal = DAL::new(state.database.clone());
        let km = DbKeyManager::new(dal.clone());
        let signer = DbPackageSigner::new(dal);
        let master_key = [0u8; 32];

        let key_info = km
            .create_signing_key(org_id, "contract-test-key", &master_key)
            .await
            .expect("create_signing_key");
        km.trust_public_key(org_id, &key_info.public_key, Some("self"))
            .await
            .expect("trust_public_key");

        // Sign the bytes with the org's key. The payload is unique per test
        // run. The signature goes to the server as the `signature` field of
        // the upload (CLOACINA-T-1062); no row is stored before the upload.
        let pkg_bytes = format!(
            "signed contract-test payload {}",
            cloacina::UniversalUuid::new_v4()
        )
        .into_bytes();
        let pkg_bytes = pkg_bytes.as_slice();
        let tf = NamedTempFile::new().unwrap();
        tf.as_file()
            .write_all(pkg_bytes)
            .expect("write tempfile bytes");
        let signature = signer
            .sign_package_with_db_key(
                tf.path(),
                org_id,
                key_info.id,
                &master_key,
                /* store_signature= */ false,
            )
            .await
            .expect("sign_package_with_db_key");
        let signature = cloacina::security::DetachedSignature::from_signature_info(&signature)
            .to_json()
            .expect("signature json");

        // Upload the same bytes through the HTTP handler.
        let app = build_router(state);
        let (boundary, body) = multipart_upload_body(pkg_bytes, Some(&signature));
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants/public/workflows")
            .header("Authorization", format!("Bearer {}", token))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(body))
            .unwrap();

        let (status, body) = send_request(app, req).await;

        // Contract: a valid signature must pass the verification gate.
        // The bytes aren't a real .cloacina archive, so the registration
        // step after the gate refuses them with 400 `upload_failed`: that
        // answer is past the gate.
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body:?}");
        assert_eq!(body["code"], "upload_failed", "body: {body:?}");
    }

    // ── Signature config of the tenant runners ────────────────────────────

    /// CLOACINA-T-1037: the config of the tenant runners carries the signature
    /// requirement of the server, as the config of the admin runner does.
    #[test]
    fn tenant_runner_config_carries_the_signature_requirement() {
        let org = uuid::Uuid::new_v4();
        let on = runner_config_for_tenant_cache(
            None,
            "default",
            true,
            Some(org),
            None,
            Default::default(),
            Default::default(),
        );
        assert!(on.require_signatures());
        assert_eq!(
            on.verification_org_id(),
            Some(cloacina::UniversalUuid::from(org))
        );
        // CLOACINA-T-1062: the reconciler of a tenant's runner asks the
        // tenant's org first, then the server org.
        let mut for_tenant = on.clone();
        for_tenant.set_tenant_id("acme");
        let reconciler = for_tenant.reconciler_config();
        assert!(reconciler.require_signatures);
        assert_eq!(
            reconciler.signature_org_ids(),
            vec![
                cloacina::security::tenant_org_id("acme"),
                cloacina::UniversalUuid::from(org)
            ]
        );
        assert!(reconciler.signature_trust_database.is_none());

        let off = runner_config_for_tenant_cache(
            None,
            "default",
            false,
            None,
            None,
            Default::default(),
            Default::default(),
        );
        assert!(!off.require_signatures());
        assert_eq!(off.verification_org_id(), None);
    }

    /// CLOACINA-T-0811: leader election with a Postgres advisory lock.
    ///
    /// This is a `#[serial]` server lib test on the real Postgres `Database` of
    /// `test_state()`. It is not in `crates/cloacina/tests/integration/`.
    /// The unit under test, `with_fleet_leadership`, is in `cloacina-server`. It
    /// needs a live `Database` with a pool of more than one connection.
    ///
    /// The pool of the shared test runner (size 10) gives the 2 or more sessions
    /// that the test needs. The "leader" closure holds the lock on one pooled
    /// connection. Meanwhile, a concurrent attempt gets a *different* connection.
    /// It must see that another session holds the lock.
    #[tokio::test]
    #[serial]
    async fn fleet_leadership_is_mutually_exclusive() {
        use crate::autoscaler::leader::with_fleet_leadership;

        let db = test_state().await.database;

        // Defensively release the key in case a prior aborted run left it held on
        // a pooled session this process might reuse.
        if let Ok(conn) = db.get_postgres_connection().await {
            let _ = conn
                .interact(|conn| {
                    use diesel::RunQueryDsl;
                    diesel::sql_query("SELECT pg_advisory_unlock_all()").execute(conn)
                })
                .await;
        }

        // Gate: the leader closure signals once it holds the lock, then blocks
        // until we release it — keeping leadership open while a second caller
        // tries to acquire it.
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

        let leader_db = db.clone();
        let leader = tokio::spawn(async move {
            with_fleet_leadership(&leader_db, || async move {
                entered_tx.send(()).expect("signal leadership entered");
                release_rx.await.expect("await release");
                42u32
            })
            .await
        });

        // Wait until the leader is holding the lock.
        entered_rx.await.expect("leader should enter");

        // A second attempt, while the leader holds the lock, must NOT acquire it.
        let blocked = with_fleet_leadership(&db, || async { 99u32 }).await;
        assert_eq!(
            blocked, None,
            "second caller must not win leadership while the lock is held"
        );

        // Release the leader; it runs `work` and unlocks.
        release_tx.send(()).expect("release leader");
        let leader_out = leader.await.expect("leader task joins");
        assert_eq!(
            leader_out,
            Some(42),
            "leader should have run work and returned its output"
        );

        // After unlock, leadership is acquirable again.
        let after = with_fleet_leadership(&db, || async { 7u32 }).await;
        assert_eq!(
            after,
            Some(7),
            "leadership must be re-acquirable once the lock is released"
        );
    }

    // ── Auth lifecycle: OIDC refresh + login throttle (CLOACINA-T-0923) ──────

    use crate::identity::{ResolvedPrincipal, mint_for_principal};
    use crate::routes::local_auth::LoginThrottleConfig;
    use cloacina::dal::unified::login_throttle::ThrottlePolicy;

    const TEST_ISSUER: &str = "https://idp.test/realms/cloacina";

    /// Makes a key as an OIDC callback does, and opens its login session.
    /// Gives `(plaintext_key, key_id)`.
    async fn mint_oidc_session(
        state: &AppState,
        tenant: Option<&str>,
        role: &str,
        key_ttl: std::time::Duration,
        session_deadline: chrono::DateTime<chrono::Utc>,
    ) -> (String, uuid::Uuid) {
        let principal = ResolvedPrincipal {
            tenant: tenant.map(str::to_string),
            role: role.to_string(),
            provenance: format!("oidc:{TEST_ISSUER}:sub-{}", uuid::Uuid::new_v4()),
            max_priority: None,
        };
        let (plaintext, info) = mint_for_principal(state, &principal, key_ttl)
            .await
            .expect("mint minted-login key");
        cloacina::dal::DAL::new(state.database.clone())
            .oidc_sessions()
            .create_session(info.id, TEST_ISSUER, session_deadline)
            .await
            .expect("open oidc session");
        (plaintext, info.id)
    }

    fn refresh_request(token: &str) -> axum::http::Request<Body> {
        axum::http::Request::builder()
            .method("POST")
            .uri("/v1/auth/refresh")
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    }

    /// UC2 happy path: an OIDC login refreshes without a second trip through
    /// the IdP. It keeps EXACTLY its tenant and role, and never gets god mode. The
    /// refresh rotates out the old key.
    #[tokio::test]
    #[serial]
    async fn oidc_refresh_preserves_scope_and_rotates_the_old_key() {
        let state = test_state().await;
        let (token, old_key_id) = mint_oidc_session(
            &state,
            Some("public"),
            "write",
            std::time::Duration::from_secs(900),
            chrono::Utc::now() + chrono::Duration::hours(8),
        )
        .await;

        let (status, body) =
            send_request(build_router(state.clone()), refresh_request(&token)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "OIDC refresh must no longer be 501: {body}"
        );

        // Scope is preserved verbatim — refresh is not a re-authorization.
        assert_eq!(body["tenant_id"], "public");
        assert_eq!(body["role"], "write");
        let new_token = body["key"]
            .as_str()
            .expect("refresh returns a key")
            .to_string();
        assert_ne!(new_token, token, "refresh must issue a NEW key");

        // The new key is real, still scoped, and is NOT admin. `whoami` reads
        // straight off the authenticated key, so this asserts the persisted
        // grant rather than the response body echoing itself.
        let (status, who) = send_request(
            build_router(state.clone()),
            axum::http::Request::builder()
                .uri("/v1/auth/whoami")
                .header("Authorization", format!("Bearer {new_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "refreshed key must authenticate");
        assert_eq!(who["tenant_id"], "public");
        assert_eq!(who["role"], "write");
        assert_eq!(
            who["is_admin"], false,
            "a refreshed key must never acquire god mode"
        );

        // The old key is revoked, so a stolen pre-refresh key is dead.
        state.key_cache.clear().await;
        let (status, _) = send_request(build_router(state.clone()), refresh_request(&token)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "the pre-refresh key must be revoked"
        );

        // ...and the session row followed the new key rather than being orphaned.
        let dal = cloacina::dal::DAL::new(state.database.clone());
        assert!(
            dal.oidc_sessions()
                .get_session(old_key_id)
                .await
                .expect("session lookup")
                .is_none(),
            "the session must not still point at the rotated-out key"
        );
    }

    /// A refresh can extend the key, but never the session. After the absolute
    /// deadline, the user must do the full OIDC flow again. The server revokes
    /// the key of the user, and does not keep it alive for its TTL.
    #[tokio::test]
    #[serial]
    async fn oidc_refresh_stops_at_the_absolute_session_deadline() {
        let state = test_state().await;
        let (token, _) = mint_oidc_session(
            &state,
            Some("public"),
            "read",
            std::time::Duration::from_secs(900),
            chrono::Utc::now() - chrono::Duration::minutes(1),
        )
        .await;

        let (status, _) = send_request(build_router(state.clone()), refresh_request(&token)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "a session past its deadline must not refresh"
        );

        state.key_cache.clear().await;
        let (status, _) = send_request(
            build_router(state.clone()),
            axum::http::Request::builder()
                .uri("/v1/auth/whoami")
                .header("Authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "the key must be revoked when its session ends, not left to lapse"
        );
    }

    /// A key whose 15-minute TTL is over cannot refresh. The `guard` middleware
    /// refuses it before the handler runs. This is correct. It is the documented
    /// reason that the SPA refreshes on a timer, not on demand after an idle time.
    #[tokio::test]
    #[serial]
    async fn refresh_after_the_key_expired_is_rejected_not_resurrected() {
        let state = test_state().await;
        // TTL of zero → `expires_at == now`, which `validate_hash` treats as
        // expired (it requires `expires_at > now`).
        let (token, _) = mint_oidc_session(
            &state,
            Some("public"),
            "read",
            std::time::Duration::from_secs(0),
            chrono::Utc::now() + chrono::Duration::hours(8),
        )
        .await;

        let (status, _) = send_request(build_router(state.clone()), refresh_request(&token)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "an expired key must not be refreshable even inside a live session"
        );
    }

    /// A key with no session row (never opened, or logged out) cannot refresh.
    /// A logout must be final.
    #[tokio::test]
    #[serial]
    async fn oidc_refresh_denied_without_a_session_row() {
        let state = test_state().await;
        let principal = ResolvedPrincipal {
            tenant: Some("public".into()),
            role: "read".into(),
            provenance: format!("oidc:{TEST_ISSUER}:sub-{}", uuid::Uuid::new_v4()),
            max_priority: None,
        };
        let (token, _) =
            mint_for_principal(&state, &principal, std::time::Duration::from_secs(900))
                .await
                .expect("mint");

        let (status, _) = send_request(build_router(state.clone()), refresh_request(&token)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "no session row ⇒ no refresh"
        );
    }

    // ── Login throttle (COLLIERY-I-0117 OQ-13) ─────────────────────────────────────

    /// A state whose throttle locks fast and forgets fast, with the IP scope
    /// off. Each test request has the same `unknown` peer, so an IP counter
    /// would leak between tests.
    fn with_fast_throttle(state: &mut AppState, threshold: i32, lock: chrono::Duration) {
        state.login_throttle = LoginThrottleConfig {
            username: ThrottlePolicy {
                threshold,
                base_lock: lock,
                max_lock: lock,
                decay: chrono::Duration::minutes(15),
            },
            ip: None,
            trust_proxy_headers: false,
        };
    }

    /// Makes a local account with a unique username, because the test database
    /// stays between runs. Gives the username.
    async fn create_local_account(state: &AppState, password: &str) -> String {
        let username = format!("t0923-{}", uuid::Uuid::new_v4().simple());
        cloacina::dal::DAL::new(state.database.clone())
            .local_accounts()
            .create(&username, password, Some("public"), "read")
            .await
            .expect("create local account");
        username
    }

    fn login_request(username: &str, password: &str) -> axum::http::Request<Body> {
        axum::http::Request::builder()
            .method("POST")
            .uri("/v1/auth/local/login")
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "username": username,
                    "password": password,
                    "tenant": "public",
                })
                .to_string(),
            ))
            .unwrap()
    }

    /// The core OQ-13 contract. Failures in sequence lock the *login* of the
    /// account. While the lock holds, it refuses even the CORRECT password. The
    /// lock ends by itself, without an operator.
    #[tokio::test]
    #[serial]
    async fn login_lockout_triggers_blocks_the_right_password_then_expires() {
        let mut state = test_state().await;
        with_fast_throttle(&mut state, 3, chrono::Duration::milliseconds(600));
        let password = "correct-horse-battery-staple";
        let username = create_local_account(&state, password).await;

        // Up to the threshold: ordinary 401s.
        for i in 0..3 {
            let (status, _) = send_request(
                build_router(state.clone()),
                login_request(&username, "wrong"),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "attempt {i} should be 401"
            );
        }

        // The crossing attempt locks the key.
        let response = build_router(state.clone())
            .oneshot(login_request(&username, "wrong"))
            .await
            .expect("request");
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            response
                .headers()
                .contains_key(axum::http::header::RETRY_AFTER),
            "a throttled response must tell the client when to come back"
        );

        // The whole point: while locked, even the right password is refused.
        // Without this the lock would only slow an attacker down, not stop one
        // who guesses correctly on the next try.
        let (status, _) = send_request(
            build_router(state.clone()),
            login_request(&username, password),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "a live lock must gate the password check, not follow it"
        );

        // ...and it lifts by itself.
        tokio::time::sleep(std::time::Duration::from_millis(900)).await;
        let (status, body) = send_request(
            build_router(state.clone()),
            login_request(&username, password),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the lock must expire without an admin unlocking anything: {body}"
        );
    }

    /// A real user who at last gives the correct password must not stay one
    /// failure from a lockout.
    #[tokio::test]
    #[serial]
    async fn successful_login_clears_the_failure_counter() {
        let mut state = test_state().await;
        with_fast_throttle(&mut state, 3, chrono::Duration::seconds(60));
        let password = "right-password-eventually";
        let username = create_local_account(&state, password).await;

        for _ in 0..3 {
            send_request(
                build_router(state.clone()),
                login_request(&username, "nope"),
            )
            .await;
        }
        let (status, _) = send_request(
            build_router(state.clone()),
            login_request(&username, password),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "3 failures is at, not over, the threshold"
        );

        // If the counter had carried over, the very next failure would lock.
        for i in 0..3 {
            let (status, _) = send_request(
                build_router(state.clone()),
                login_request(&username, "nope"),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "post-success failure {i} must be counted from zero"
            );
        }
    }

    /// Correct across replicas (the CLOACINA-T-0916 lesson). Two separate server states
    /// on the same database must share the throttle state. The second state
    /// enforces a lockout from the first. A clear on one state releases the
    /// other.
    #[tokio::test]
    #[serial]
    async fn throttle_state_is_shared_across_two_server_handles() {
        let mut state_a = test_state().await;
        with_fast_throttle(&mut state_a, 3, chrono::Duration::seconds(60));
        let mut state_b = test_state().await;
        with_fast_throttle(&mut state_b, 3, chrono::Duration::seconds(60));

        let password = "shared-state-password";
        let username = create_local_account(&state_a, password).await;

        // Replica A absorbs two failures, replica B the next two.
        for _ in 0..2 {
            send_request(build_router(state_a.clone()), login_request(&username, "x")).await;
        }
        let (status, _) =
            send_request(build_router(state_b.clone()), login_request(&username, "x")).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "B must continue A's count, not start its own"
        );
        let (status, _) =
            send_request(build_router(state_b.clone()), login_request(&username, "x")).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "4th failure locks");

        // The lock decided on B is enforced on A — the whole reason this state
        // is a DB row and not a per-replica map.
        let (status, _) = send_request(
            build_router(state_a.clone()),
            login_request(&username, password),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "a lockout must not be escapable by hitting a different replica"
        );
    }

    /// An unknown username gets the same throttle as a real one. Thus the 429
    /// does not tell which usernames exist.
    #[tokio::test]
    #[serial]
    async fn unknown_usernames_throttle_identically_to_real_ones() {
        let mut state = test_state().await;
        with_fast_throttle(&mut state, 2, chrono::Duration::seconds(60));
        let ghost = format!("t0923-ghost-{}", uuid::Uuid::new_v4().simple());

        for _ in 0..2 {
            let (status, _) =
                send_request(build_router(state.clone()), login_request(&ghost, "x")).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, _) =
            send_request(build_router(state.clone()), login_request(&ghost, "x")).await;
        assert_eq!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "a nonexistent account must reach the same 429 a real one does"
        );
    }

    /// The source-IP scope catches one host that tries many DIFFERENT
    /// usernames. No one username alone goes over the username threshold.
    #[tokio::test]
    #[serial]
    async fn ip_scope_catches_a_username_spray() {
        let mut state = test_state().await;
        // Trust XFF so the test can present a distinct client address; without
        // it every test request shares one peer and the counters would bleed.
        state.login_throttle = LoginThrottleConfig {
            username: ThrottlePolicy {
                threshold: 100,
                base_lock: chrono::Duration::seconds(60),
                max_lock: chrono::Duration::seconds(60),
                decay: chrono::Duration::minutes(15),
            },
            ip: Some(ThrottlePolicy {
                threshold: 3,
                base_lock: chrono::Duration::seconds(60),
                max_lock: chrono::Duration::seconds(60),
                decay: chrono::Duration::minutes(15),
            }),
            trust_proxy_headers: true,
        };
        let attacker_ip = format!("198.51.100.{}", (uuid::Uuid::new_v4().as_u128() % 250) + 1);

        let spray = |user: String| {
            let mut req = login_request(&user, "x");
            req.headers_mut().insert(
                "x-forwarded-for",
                axum::http::HeaderValue::from_str(&attacker_ip).unwrap(),
            );
            req
        };

        for _ in 0..3 {
            let user = format!("t0923-spray-{}", uuid::Uuid::new_v4().simple());
            let (status, _) = send_request(build_router(state.clone()), spray(user)).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "no single username is anywhere near its own threshold"
            );
        }
        let user = format!("t0923-spray-{}", uuid::Uuid::new_v4().simple());
        let (status, _) = send_request(build_router(state.clone()), spray(user)).await;
        assert_eq!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "the source-IP counter must catch what the username counter cannot"
        );
    }
}
