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
//! - `startup_migrations` and `db_wait`: the start sequence.
//! - `tenant_runner_cache` and `package_load`: the live runner of each
//!   tenant, and the load of its packages.
//! - [`fleet_executor`], `fleet_coordinator`, `agent_registry`,
//!   `fleet_sweep`, [`fleet_poll_dispatcher`] and [`reactor_assigner`]: work
//!   sent to the agent fleet, and the roster of agents.
//! - [`actuator`] and `autoscaler`: the size of each tenant's agent pools.
//! - `identity`, `oidc`, `priority_authority` and `secrets`: who a
//!   caller is and what it may do.
//! - [`retention`], [`alerts`], `delivery_sink`, `ops_metrics`,
//!   [`task_logs`] and [`task_output`]: run history, notifications and
//!   operational data.

// CLOACINA-T-1585: CI fails on a public item with no doc, and on a
// function that returns `Result` with no `# Errors` section.
#![warn(missing_docs)]
#![warn(clippy::missing_errors_doc)]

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
pub(crate) mod agent_registry;
pub mod alerts;
pub(crate) mod autoscaler;
pub(crate) mod db_wait;
pub(crate) mod delivery_sink;
pub mod execution_mode;
pub(crate) mod fleet_coordinator;
pub mod fleet_executor;
pub mod fleet_poll_dispatcher;
pub(crate) mod fleet_sweep;
pub(crate) mod identity;
pub(crate) mod oidc;
pub mod openapi;
pub(crate) mod ops_metrics;
pub(crate) mod package_load;
pub(crate) mod package_sources;
pub(crate) mod placement_check;
pub(crate) mod priority_authority;
pub mod reactor_assigner;
mod reactor_metrics;
pub mod retention;
pub mod routes;
pub(crate) mod secrets;
pub(crate) mod startup_migrations;
pub mod task_logs;
pub mod task_output;
pub(crate) mod tenant_provision;
pub(crate) mod tenant_runner_cache;
pub mod tenants_file;
pub mod upload_limit;

mod boot;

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
    ///
    /// # Errors
    ///
    /// Returns an error when an origin, a method or a header does not parse.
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

use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::database::Database;
use cloacina::reactor::endpoints::EndpointRegistry;
use cloacina::runner::DefaultRunner;
use cloacina::security::SecurityConfig;
use cloacina_service_dal::ServiceDal;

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
    /// Makes an empty cache. `database_url` is the URL that the tenant pools
    /// connect to.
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
    ///
    /// # Errors
    ///
    /// Returns an error when the migration of the tenant schema fails, or the
    /// open of the tenant pool fails.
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
    /// Makes the DALs on the cache `cache`. `admin_db` serves `public` when the
    /// cache has no own pool for it.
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
    /// The admin database of the server.
    pub database: Database,
    /// The global runner. The tenant `public` uses it.
    pub runner: Arc<DefaultRunner>,
    /// The cache of the validated API key hashes.
    pub key_cache: Arc<crate::routes::auth::KeyCache>,
    /// The registry that maps a tenant and an endpoint name to its channels.
    pub endpoint_registry: EndpointRegistry,
    /// The scheduler of the computation graphs.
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
    /// The security settings of package verification.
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
    /// CLOACINA-T-1566: whether this server runs each task in its own process
    /// ([`ExecutionMode::tasks_run_in_process`](crate::execution_mode::ExecutionMode::tasks_run_in_process)).
    /// The ops metrics snapshot reports it.
    pub tasks_run_in_process: bool,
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
///
/// # Errors
///
/// Returns a message when `seconds` is `u64::MAX`.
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

/// The settings of one server run. `main` resolves each one from the
/// command line, the environment and the defaults, and gives them to [`run`].
pub struct ServerRunConfig {
    /// The home of the server. The log files go in `<home>/logs`, and the
    /// bootstrap admin key in `<home>/bootstrap-key`.
    pub home: std::path::PathBuf,
    /// The address of the HTTP API.
    pub bind: SocketAddr,
    /// CLOACINA-T-1025: with a value, the server serves `/metrics` only on
    /// this address, and the main listener answers 404 for it. `None` keeps
    /// `/metrics` on `bind`.
    pub metrics_bind: Option<SocketAddr>,
    /// The URL of the Postgres database.
    pub database_url: String,
    /// True for the `debug` log level. False reads `RUST_LOG`, with `info` as
    /// the default.
    pub verbose: bool,
    /// The bootstrap admin key to make when no live platform admin key
    /// exists. `None` makes a new key.
    pub bootstrap_key: Option<String>,
    /// True when each package must have a valid signature.
    pub require_signatures: bool,
    /// The server-wide owner ID of trusted signing keys. Each tenant trusts
    /// the keys of this owner too. With no value, each tenant trusts only its
    /// own keys (CLOACINA-A-0018).
    pub verification_org_id: Option<uuid::Uuid>,
    /// The interval of the registry reconciler of each runner. `None` keeps
    /// the default of the runner.
    pub reconcile_interval: Option<std::time::Duration>,
    /// The warning limit of the number of tenant runners (CLOACINA-T-1031).
    /// The server reads zero as 1.
    pub tenant_runner_cache_size: usize,
    /// How long a tenant delete waits for the runs of the tenant to end.
    pub tenant_deletion_drain_timeout: std::time::Duration,
    /// The number of daily log files to keep. Zero keeps all of them.
    pub log_retention_days: u64,
    /// Where tenant code runs (CLOACINA-T-1075): the single-trust setting,
    /// the executor that gets each task (CLOACINA-T-0640), and how packages
    /// load. `main` resolves it with `ExecutionMode::resolve`. The start
    /// compares the executor key with the registered executors.
    pub execution_mode: crate::execution_mode::ExecutionMode,
    /// The heartbeat interval of the agents, in seconds (CLOACINA-T-0639).
    /// The server sends it to each agent, and the heartbeat sweeper ticks at
    /// this interval.
    pub agent_heartbeat_interval_s: u32,
    /// The missed heartbeats after which the sweeper marks an agent dead.
    /// An agent is dead after the interval multiplied by this number.
    pub agent_liveness_misses: u32,
    /// CLOACINA-T-1014: the default and the maximum time limit of a fleet task.
    /// A task with a limit of its own gets that limit, capped at the maximum.
    pub fleet_task_time_limits: crate::fleet_executor::FleetTaskTimeLimits,
    /// CLOACINA-T-1064: how long a fleet task waits, per attempt, while agents
    /// cannot fetch its package artifact. Zero: no wait.
    pub fleet_artifact_fetch_wait: std::time::Duration,
    /// CLOACINA-T-1047: the warning and the hard limit on the size of a task
    /// context, for every runner and the fleet executor of this server.
    pub context_limits: cloacina::executor::ContextSizeLimits,
    /// The CORS settings (CLOACINA-T-0643 / REQ-009). CORS is off until the
    /// operator sets at least one allowed origin.
    pub cors: CorsConfig,
    /// Retention of run history and acked outbox rows (CLOACINA-T-1023).
    pub retention: retention::RetentionConfig,
    /// CLOACINA-T-1035: how long to wait at start for the database to accept
    /// a connection. Zero means one try.
    pub database_wait_timeout: std::time::Duration,
}

/// Runs the API server until a signal tells it to stop.
///
/// It runs one function of the `boot` module for each start phase, in this order:
///
/// 1. Check the settings (CORS, route coverage, OIDC map), and set the
///    process-wide state.
/// 2. Install the logs and the metrics recorder.
/// 3. Make the runner settings and the admin pool, wait up to
///    `database_wait_timeout` for the database, and run the migrations.
/// 4. Start the runner of `public`, the graph scheduler, the delivery
///    substrate, the ownership watchdog and the fleet roster.
/// 5. Make the tenant runners, the OIDC sign-in and the fleet actuator, and
///    build the state of the routes. Make the bootstrap keys.
/// 6. Start the background loops, the fleet executor of `public`, the
///    heartbeat sweeper, the fleet control loop and the tenants file.
/// 7. Serve HTTP until SIGINT or SIGTERM, then shut down gracefully.
///
/// # Invariants
///
/// The order of the phases is part of the behaviour. The start registers
/// the reactor host and the load checks before the first runner. A
/// reconciler takes them when the start makes it. The migrations
/// end before any runner starts.
///
/// The listeners bind only after every start phase, so nothing answers
/// `/ready` until the server can serve. The
/// shutdown sender of the background loops lives until this function
/// returns. The loops stop when it drops.
///
/// # Errors
///
/// It gives the first error that stops the start. These errors stop it:
///
/// - a setting that is not valid
/// - a database that does not answer in time, or a migration that fails
/// - no reactor-ownership session
/// - an actuator that refuses to start, or an unknown default executor
/// - a tenants file that the server cannot read
/// - a listener that cannot bind
///
/// After the start, it gives an error only when the HTTP server fails.
///
/// # Locking
///
/// It holds no lock of its own. On Postgres, the reactor-ownership session
/// keeps one pooled connection for the life of the server. That connection
/// holds the advisory locks of the reactors of this replica. Each tick of
/// the fleet control loop runs only while it holds the fleet advisory lock.
pub async fn run(config: ServerRunConfig) -> Result<()> {
    let cors_layer = boot::settings::check(&config)?;
    boot::settings::prepare_process();
    let _log_guard = boot::telemetry::init_logging(&config)?;
    boot::telemetry::log_start(&config);
    let metrics_handle = boot::metrics::install()?;

    let (runner_config, plan) = boot::database::plan_runner(&config)?;
    let admin_database = boot::database::connect_admin(&config, &runner_config)?;
    boot::database::wait_for_database(&config, &admin_database).await?;
    boot::database::migrate(&config, &admin_database).await?;
    boot::database::register_load_checks(&admin_database);
    let public =
        boot::database::start_public_runner(&config, runner_config, &admin_database).await?;

    let graphs =
        boot::graphs::build_graph_scheduler(&config, &admin_database, &public.database).await?;
    let substrate = boot::graphs::start_substrate(&config, &graphs);
    boot::graphs::spawn_ownership_watchdog(&graphs, &substrate);
    // Wire graph scheduler into the runner so the reconciler can route CG packages
    public
        .runner
        .set_graph_scheduler(graphs.graph_scheduler.clone())
        .await;
    let roster = boot::fleet::start_roster(&config, &plan, &admin_database, &graphs, &substrate);
    let core = boot::Core {
        plan,
        metrics_handle,
        admin_database,
        graphs,
        substrate,
        roster,
    };

    boot::loops::spawn_alerts(&core)?;
    let (tenant_runners, secret_resolver_factory) =
        boot::fleet::build_tenant_runners(&config, &core, &public.priority_lookup);
    let oidc = boot::auth::discover_oidc(&core.admin_database).await;
    let limits = boot::actuator::agent_limits_from_env();
    let actuator = boot::actuator::start_actuator(&config, &core.admin_database).await?;
    #[cfg(feature = "postgres")]
    crate::routes::auth::spawn_key_revocation_listener(
        config.database_url.clone(),
        actuator.key_cache.clone(),
        core.substrate.shutdown_rx.clone(),
    );

    let state = boot::state::build_state(
        &config,
        &core,
        public,
        tenant_runners,
        oidc,
        limits,
        actuator,
    );
    boot::state::bootstrap_keys(&config, &state).await?;
    boot::loops::spawn_background_loops(&config, &core, &state);
    boot::fleet::register_global_executor(&config, &core, &state, &secret_resolver_factory);
    boot::fleet::check_default_executor(&core.plan, &state)?;
    boot::fleet::spawn_heartbeat_sweeper(&config, &core, &state);
    boot::control_loop::spawn_control_loop(&core, &state);
    boot::loops::start_tenants_file(&core, &state).await?;

    boot::serve::serve(&config, state, cors_layer).await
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
        // CLOACINA-T-1598: the keys of each tenant of the caller's OIDC login.
        .post("/auth/memberships", crate::routes::session::memberships)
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
        // The detail of one version, in service or not (CLOACINA-T-1576).
        .get(
            "/tenants/{tenant_id}/workflows/{name}/versions/{version}",
            crate::routes::workflows::get_workflow_version,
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
///
/// # Errors
///
/// Returns a `CoverageError` when a route has no row in the table, or a row
/// has no route.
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
    keys: &[cloacina_service_dal::api_keys::ApiKeyInfo],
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
// Cognitive complexity 34 (limit 25), 6 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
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
mod tests;
