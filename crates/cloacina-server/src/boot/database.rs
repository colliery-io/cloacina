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

//! The runner settings, the database pools, the wait for the database, the
//! migrations, and the runner of the `public` tenant.

use super::LOG_TARGET;
use std::sync::Arc;

use anyhow::{Context, Result};
use cloacina::database::Database;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use tracing::{info, warn};

use crate::ServerRunConfig;
use crate::{
    builder_keys, db_wait, placement_check, priority_authority, secrets, startup_migrations,
};

/// Where the work of this server runs, from its execution mode.
pub(crate) struct ExecutorPlan {
    /// The executor key that gets each task: `default` or `fleet`.
    pub(crate) default_executor: String,
    /// How the reconcilers load a package.
    pub(crate) package_load_mode: cloacina::registry::PackageLoadMode,
    /// True when the default executor is the agent fleet.
    pub(crate) use_fleet: bool,
    /// The host of the reactors that run on agents, in the graph runner.
    /// `None` when the reactors run in this process.
    pub(crate) late_reactor_host: Option<Arc<crate::reactor_assigner::LateReactorHost>>,
}

/// Builds the configuration of the `public` runner, and the executor plan.
/// It logs the execution mode. When the reactors run on agents, it registers
/// the reactor host. Call it before the start makes a runner: a reconciler
/// takes the host when it starts.
///
/// # Errors
///
/// It gives an error when the runner configuration is not valid.
pub(crate) fn plan_runner(config: &ServerRunConfig) -> Result<(DefaultRunnerConfig, ExecutorPlan)> {
    let mut runner_builder = DefaultRunnerConfig::builder();
    runner_builder = runner_builder.registry_storage_backend("database");
    // CLOACINA-T-1045: one server-wide ageing interval for waiting work.
    runner_builder = runner_builder.priority_aging_interval(crate::priority_aging_interval());
    // CLOACINA-T-1047: one server-wide limit on the size of a task context.
    runner_builder = runner_builder
        .context_warn_bytes(config.context_limits.warn_bytes)
        .context_max_bytes(config.context_limits.max_bytes);
    if let Some(interval) = config.reconcile_interval {
        runner_builder = runner_builder.registry_reconcile_interval(interval);
    }
    // CLOACINA-T-0571, CLOACINA-T-1062: forward the verification config into
    // the runner so the reconciler's signature check at load fires even
    // when packages reach `workflow_packages` via paths other than the
    // upload route. This runner serves `public`: its packages, signature
    // rows and the trusted keys are in one database.
    runner_builder = runner_builder
        .require_signatures(config.require_signatures)
        .verification_org_id(
            config
                .verification_org_id
                .map(cloacina::UniversalUuid::from),
        );
    // Default executor (CLOACINA-T-0640): every task dispatches to this one
    // executor key. `"default"` keeps all work on the in-process thread
    // executor; `"fleet"` sends it to the execution-agent fleet. Applied to BOTH
    // the global runner and every per-tenant runner — tenant workflows execute
    // on per-tenant runners (TenantRunnerCache, CLOACINA-T-0580), so the setting must
    // reach them too or fleet dispatch never fires for tenant tasks (the only
    // kind the server runs). The key is validated against the registered
    // executors after registration below.
    let default_executor = config.execution_mode.default_executor.clone();
    let package_load_mode = config.execution_mode.package_load_mode;
    let use_fleet = default_executor == "fleet";
    info!(target: LOG_TARGET, default_executor = %default_executor, "Default executor configured");
    // CLOACINA-T-1075: where tenant code runs. Single trust is a warning: it
    // is a choice an operator must see in the log.
    if config.execution_mode.single_trust {
        warn!(target: LOG_TARGET, "{}", config.execution_mode.start_line());
    } else {
        info!(target: LOG_TARGET, "{}", config.execution_mode.start_line());
    }
    // CLOACINA-T-1317, CLOACINA-A-0024: a server that runs no tenant code in
    // its process runs its reactors on agents, in the graph runner. With
    // single trust they stay in the server process. The host is registered
    // before any runner is made: a reconciler takes it when it is made.
    let runner_mode =
        use_fleet && package_load_mode == cloacina::registry::PackageLoadMode::MetadataOnly;
    let late_reactor_host = runner_mode.then(|| {
        let host = Arc::new(crate::reactor_assigner::LateReactorHost::default());
        cloacina::reactor::host::register_reactor_host(host.clone());
        info!(target: LOG_TARGET, "reactive graphs run on agents, in the graph runner");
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
    Ok((
        runner_config,
        ExecutorPlan {
            default_executor,
            package_load_mode,
            use_fleet,
            late_reactor_host,
        },
    ))
}

/// Makes the admin pool. It does not connect yet.
///
/// # Errors
///
/// It gives an error when the database URL is not valid.
pub(crate) fn connect_admin(
    config: &ServerRunConfig,
    runner_config: &DefaultRunnerConfig,
) -> Result<Database> {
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
        &config.database_url,
        "cloacina",
        runner_config.db_pool_size(),
        None,
    )
    .and_then(|db| db.with_search_path_head(cloacina::database::GLOBAL_SCHEMA))
    .context("admin pool")?;
    Ok(admin_database)
}

/// Waits until the database accepts a connection, with backoff, for at most
/// `database_wait_timeout`.
///
/// # Errors
///
/// It gives an error when no connection opens in that time.
pub(crate) async fn wait_for_database(
    config: &ServerRunConfig,
    admin_database: &Database,
) -> Result<()> {
    // CLOACINA-T-1035: on a fresh install Postgres can come up after the
    // server. Wait for a connection, with backoff, before the migrations.
    // The HTTP listener binds later, so nothing answers `/ready` meanwhile.
    db_wait::wait_until_connected(
        config.database_wait_timeout,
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
        tracing::error!(target: LOG_TARGET, "{e}");
        anyhow::anyhow!(e)
    })?;
    Ok(())
}

/// Runs the migrations of `public` and of each tenant schema, and moves the
/// global tables to their schema. With a KEK, it also checks the stored
/// secrets and makes the builder keys.
///
/// # Errors
///
/// It gives an error when the migration of a schema or the rewrite of a secret
/// fails. It also gives one when it cannot read the members of the old roles.
pub(crate) async fn migrate(config: &ServerRunConfig, admin_database: &Database) -> Result<()> {
    // CLOACINA-T-1056: `public`, then each tenant schema. A tenant schema
    // that cannot be migrated stops the start.
    startup_migrations::migrate_at_start(admin_database, startup_migrations::TenantSchemas::All)
        .await
        .map_err(|e| {
            tracing::error!(target: LOG_TARGET, "{e}");
            anyhow::anyhow!(e)
        })?;
    // CLOACINA-T-1080: the global tables move to `cloacina_global`, then
    // `public` gets its server role.
    startup_migrations::split_global_at_start(admin_database)
        .await
        .map_err(|e| {
            tracing::error!(target: LOG_TARGET, "{e}");
            anyhow::anyhow!(e)
        })?;
    // CLOACINA-A-0030: name each membership in a role of 0.15 that the new
    // roles do not have.
    startup_migrations::warn_old_role_members(
        admin_database,
        startup_migrations::TenantSchemas::All,
    )
    .await
    .map_err(|e| {
        tracing::error!(target: LOG_TARGET, "{e}");
        anyhow::anyhow!(e)
    })?;
    // CLOACINA-T-1139: name each schema whose data key does not unwrap in the
    // form bound to its tenant. Without a KEK no secret can be read, so there
    // is nothing to check.
    match cloacina::security::SecretStoreResolver::kek_from_env() {
        Ok(kek) => {
            startup_migrations::check_secrets_at_start(
                admin_database,
                &config.database_url,
                startup_migrations::TenantSchemas::All,
                &kek,
            )
            .await
            .map_err(|e| {
                tracing::error!(target: LOG_TARGET, "{e}");
                anyhow::anyhow!(e)
            })?;
        }
        Err(e) => info!(target: LOG_TARGET, "stored secrets not checked for the bound form: {e}"),
    }
    make_builder_keys(config.require_signatures, admin_database).await
}

/// Makes the builder key of each tenant that has none (CLOACINA-T-1779).
/// Without a KEK it makes none. The log says so, as a warning when the server
/// wants signatures.
async fn make_builder_keys(require_signatures: bool, admin_database: &Database) -> Result<()> {
    match cloacina::security::SecretStoreResolver::kek_from_env() {
        Ok(kek) => builder_keys::make_at_start(admin_database, &kek)
            .await
            .context("the builder keys of the tenants")?,
        Err(e) => {
            let text = "no builder keys: the builds that this server starts are not signed";
            if require_signatures {
                warn!(target: LOG_TARGET, "{text}: {e}");
            } else {
                info!(target: LOG_TARGET, "{text}: {e}");
            }
        }
    }
    Ok(())
}

/// Registers the checks that each reconciler makes when it loads a package,
/// and the recorder of refused secret requests. Call it before the start
/// makes the first runner.
pub(crate) fn register_load_checks(admin_database: &Database) {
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
}

/// The runner of the `public` tenant, with its pool and the priority limits
/// that it shares with the routes.
pub(crate) struct PublicRunner {
    /// The pool of `public`, with the server role of `public`.
    pub(crate) database: Database,
    /// The runner of `public`.
    pub(crate) runner: DefaultRunner,
    /// The OIDC map, read once and shared with the routes.
    pub(crate) oidc_policy: Arc<crate::oidc::MappingPolicy>,
    /// How a priority limit finds the principal that asked for a run.
    pub(crate) priority_lookup: priority_authority::PrincipalLookup,
}

/// Makes the pool of `public` and starts its runner, with the priority limit
/// of who published a package or created a schedule.
///
/// # Errors
///
/// It gives an error when the pool is not valid or the runner does not
/// start.
pub(crate) async fn start_public_runner(
    config: &ServerRunConfig,
    runner_config: DefaultRunnerConfig,
    admin_database: &Database,
) -> Result<PublicRunner> {
    // CLOACINA-T-1080: `public`'s own pool, as a named tenant's: the admin
    // user, with `SET ROLE "public$server$<database>"` at each checkout. The global
    // runner runs on it; the admin pool stays for the global tables.
    // Its size is the global runner's pool size, as before the split.
    // The role holds the name that the database itself gives (CLOACINA-A-0030).
    let server_role = cloacina::database::server_role_name(
        "public",
        &admin_database
            .database_name()
            .await
            .context("the name of the database")?,
    );
    let public_database = cloacina::Database::try_new_with_schema(
        &config.database_url,
        "cloacina",
        runner_config.db_pool_size(),
        None,
    )
    .and_then(|db| db.with_search_path_head("public"))
    .and_then(|db| db.with_session_role(&server_role))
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

    info!(target: LOG_TARGET, "Connected to Postgres, migrations applied");
    Ok(PublicRunner {
        database: public_database,
        runner,
        oidc_policy,
        priority_lookup,
    })
}
