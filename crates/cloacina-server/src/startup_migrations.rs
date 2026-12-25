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

//! The migrations of server start (CLOACINA-T-1056).
//!
//! Each schema holds the same tables and its own
//! `__diesel_schema_migrations`: `public`, and one schema for each tenant.
//! The tenant create makes the tenant schema, with each migration of that
//! server version. A migration that a later version adds must then reach each
//! tenant schema that exists. Thus the start migrates `public` and then each
//! tenant schema.
//!
//! - Each schema is one transaction that first takes the migration lock
//!   (CLOACINA-T-1042). Replicas that start together migrate each schema
//!   once. The others wait for the lock and then find nothing pending.
//! - When the migration of a tenant fails, its transaction rolls back and the
//!   tenant does not change. The start goes on to the other tenants and logs
//!   each failure with the name of the tenant. Then it fails with an error
//!   that names each tenant that failed.
//! - The server does not start after such a failure. A connection of a tenant
//!   reads `<tenant>, public`. Thus it looks in `public` for a table that
//!   the tenant schema does not have. The server role of the tenant has no
//!   access there (CLOACINA-T-1080).
//! - Each migration run of a tenant schema also gives the build role and the
//!   server role of the tenant their grants again. It makes the roles if they
//!   do not exist.
//! - A tenant with nothing pending costs one short transaction.

use std::time::Instant;

use cloacina::Database;
use cloacina::database::DatabaseAdmin;
use cloacina::security::{BindOutcome, SecretStore, tenant_org_id};
use tracing::{error, info, warn};

/// Which tenant schemas the start migrates.
pub enum TenantSchemas<'a> {
    /// Each tenant schema of the database
    /// (`DatabaseAdmin::list_migrated_tenant_schemas`). The server uses this.
    All,
    /// These schemas only. For tests: the tests share the test database, and a
    /// test migrates the tenants that it made and no other.
    Named(&'a [String]),
}

/// What the start migrated.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Migrated {
    /// The tenant schemas that the start examined.
    pub tenants: usize,
    /// The tenant schemas that had pending migrations. These migrations ran.
    pub tenants_changed: Vec<String>,
}

/// A tenant schema whose migration failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantFailure {
    pub tenant: String,
    pub error: String,
}

/// Why the start migrations failed.
#[derive(Debug)]
pub enum StartMigrationError {
    /// The migrations of `public` failed. The start tried no tenant schema.
    Public(String),
    /// The start could not list the tenant schemas. It tried no tenant schema.
    ListTenants(String),
    /// Some tenant schemas failed, out of the `tenants` that the start tried.
    Tenants {
        tenants: usize,
        failures: Vec<TenantFailure>,
    },
    /// The rewrite of stored secrets failed in some schemas, out of the
    /// `schemas` that the start tried (CLOACINA-T-1071).
    Secrets {
        schemas: usize,
        failures: Vec<TenantFailure>,
    },
}

impl std::fmt::Display for StartMigrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Public(e) => write!(f, "failed to run migrations: {e}"),
            Self::ListTenants(e) => write!(
                f,
                "failed to list the tenant schemas for their migrations: {e}"
            ),
            Self::Tenants { tenants, failures } => write!(
                f,
                "migrations failed in {} of {tenants} tenant schema(s): {}. Each of them is                  unchanged; the other tenant schemas are migrated. The server does not start                  until each tenant schema is migrated.",
                failures.len(),
                describe(failures)
            ),
            Self::Secrets { schemas, failures } => write!(
                f,
                "the stored secrets of {} of {schemas} schema(s) could not be rewritten in the \
                 bound form: {}. Each of them is unchanged. The server does not start until \
                 each is rewritten.",
                failures.len(),
                describe(failures)
            ),
        }
    }
}

impl std::error::Error for StartMigrationError {}

fn describe(failures: &[TenantFailure]) -> String {
    failures
        .iter()
        .map(|f| format!("'{}' ({})", f.tenant, f.error))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Migrates one tenant schema when this replica first opens the database of
/// the tenant (CLOACINA-T-1093). Returns how many migrations ran.
///
/// The start migrates each tenant schema that exists at that time. An older
/// replica can make a tenant later, during a rolling upgrade. That tenant gets
/// the migrations of that replica only. Thus each replica also migrates a
/// tenant schema the first time it opens it. It does this before it makes
/// the runner of the tenant and before the routes read the schema.
///
/// - The start migrates `public`, so there is nothing to do.
/// - A schema with no `__diesel_schema_migrations` table gets no migration, as
///   at start: it is not a tenant that this server made.
/// - Else [`DatabaseAdmin::migrate_tenant_schema`]: one transaction, under
///   the migration lock. Thus replicas that open the tenant at the same moment
///   migrate it once. Nothing pending costs one short transaction.
///
/// The function logs a failure with the name of the tenant and returns it.
/// The schema does not change.
pub async fn migrate_tenant_on_first_open(
    admin_database: &Database,
    tenant: &str,
) -> Result<usize, String> {
    if tenant == "public" {
        return Ok(0);
    }
    let admin = DatabaseAdmin::new(admin_database.clone());
    let result = async {
        if !admin.is_migrated_tenant_schema(tenant).await? {
            return Ok(0);
        }
        admin.migrate_tenant_schema(tenant).await
    }
    .await;
    match result {
        Ok(0) => Ok(0),
        Ok(ran) => {
            info!(
                tenant = %tenant,
                migrations = ran,
                "tenant schema migrated on first open"
            );
            Ok(ran)
        }
        Err(e) => {
            error!(
                tenant = %tenant,
                error = %e,
                "tenant schema not migrated on first open; the schema is unchanged and the \
                 tenant is not served on this replica until a try succeeds"
            );
            Err(format!("tenant '{tenant}': {e}"))
        }
    }
}

/// Migrates `public`, then each tenant schema of `tenants`.
// Cognitive complexity 30 (limit 25), 9 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn migrate_at_start(
    database: &Database,
    tenants: TenantSchemas<'_>,
) -> Result<Migrated, StartMigrationError> {
    let admin = DatabaseAdmin::new(database.clone());
    // CLOACINA-T-1080: with the search path `public, cloacina_global`, so a
    // later migration of a global table finds it after the move.
    admin
        .migrate_public_schema()
        .await
        .map_err(|e| StartMigrationError::Public(e.to_string()))?;
    // `public`'s build role and its grants (CLOACINA-T-1063). A tenant
    // schema gets its own with each migration run below.
    admin
        .ensure_build_role("public")
        .await
        .map_err(|e| StartMigrationError::Public(format!("build role of public: {e}")))?;
    let listed;
    let tenants: &[String] = match tenants {
        TenantSchemas::Named(names) => names,
        TenantSchemas::All => {
            listed = admin
                .list_migrated_tenant_schemas()
                .await
                .map_err(|e| StartMigrationError::ListTenants(e.to_string()))?;
            &listed
        }
    };

    let started = Instant::now();
    let mut migrated = Migrated {
        tenants: tenants.len(),
        ..Migrated::default()
    };
    let mut failures = Vec::new();
    for tenant in tenants {
        match admin.migrate_tenant_schema(tenant).await {
            Ok(0) => {}
            Ok(ran) => {
                info!(tenant = %tenant, migrations = ran, "tenant schema migrated");
                migrated.tenants_changed.push(tenant.clone());
            }
            Err(e) => {
                error!(
                    tenant = %tenant,
                    error = %e,
                    "tenant schema not migrated; the schema is unchanged"
                );
                failures.push(TenantFailure {
                    tenant: tenant.clone(),
                    error: e.to_string(),
                });
            }
        }
    }
    info!(
        tenants = migrated.tenants,
        changed = migrated.tenants_changed.len(),
        failed = failures.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "tenant schema migrations checked"
    );

    if failures.is_empty() {
        Ok(migrated)
    } else {
        Err(StartMigrationError::Tenants {
            tenants: migrated.tenants,
            failures,
        })
    }
}

/// Moves the global tables into `cloacina_global` and makes the server role
/// of `public` (CLOACINA-T-1080). It runs after [`migrate_at_start`]. The
/// migrations of `public` run first, so the same start moves a global table
/// that a migration made. The function makes the role of `public` after the
/// move, so the role never gets a grant on a global table. A failure stops
/// the start.
pub async fn split_global_at_start(
    database: &Database,
) -> Result<cloacina::database::GlobalSplit, StartMigrationError> {
    let admin = DatabaseAdmin::new(database.clone());
    let split = admin
        .split_global_schema()
        .await
        .map_err(|e| StartMigrationError::Public(format!("global tables: {e}")))?;
    match &split {
        cloacina::database::GlobalSplit::Moved {
            tables,
            outbox_rows,
        } if !tables.is_empty() || *outbox_rows > 0 => info!(
            tables = tables.len(),
            outbox_rows, "global tables moved to cloacina_global"
        ),
        cloacina::database::GlobalSplit::Moved { .. } => {}
        cloacina::database::GlobalSplit::PreviousMinor { written_by } => warn!(
            written_by = %written_by,
            "the global tables were laid out by a newer release; nothing moved"
        ),
    }
    admin
        .ensure_server_role("public")
        .await
        .map_err(|e| StartMigrationError::Public(format!("server role of public: {e}")))?;
    Ok(split)
}

/// What the start rewrite of stored secrets did (CLOACINA-T-1071).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SecretsBound {
    /// The schemas that the rewrite examined: `public` and each tenant schema.
    pub schemas: usize,
    /// The schemas whose rows the rewrite changed to the bound form.
    pub rewritten: Vec<String>,
    /// The schemas whose data key unwraps in neither form; left unchanged.
    pub unreadable: Vec<String>,
}

/// Rewrites the stored secrets of `public` and each tenant schema in the
/// bound form, once (CLOACINA-T-1071). Runs after [`migrate_at_start`].
///
/// - Each schema is one transaction that first takes the migration lock
///   ([`cloacina::security::SecretStore::bind_stored_rows`]). Replicas that
///   start together rewrite each schema once.
/// - A schema whose data key is in the bound form already costs one unwrap.
///   A second start changes nothing. A start that stops between schemas
///   leaves the rest for the next start.
/// - The rewrite does not change a schema whose data key unwraps in neither
///   form, or a secret row that does not decrypt. It logs them by name, and
///   the start goes on.
/// - The rewrite logs a database error in a schema and tries the other
///   schemas. Then the start fails, and names each schema that failed.
/// - With no KEK, the rewrite can read nothing and change nothing: the caller
///   skips this function.
// Cognitive complexity 52 (limit 25), 10 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn bind_secrets_at_start(
    database: &Database,
    database_url: &str,
    tenants: TenantSchemas<'_>,
    kek: &[u8],
) -> Result<SecretsBound, StartMigrationError> {
    let listed;
    let tenants: &[String] = match tenants {
        TenantSchemas::Named(names) => names,
        TenantSchemas::All => {
            listed = DatabaseAdmin::new(database.clone())
                .list_migrated_tenant_schemas()
                .await
                .map_err(|e| StartMigrationError::ListTenants(e.to_string()))?;
            &listed
        }
    };
    let schemas: Vec<&str> = std::iter::once("public")
        .chain(
            tenants
                .iter()
                .map(String::as_str)
                .filter(|t| *t != "public"),
        )
        .collect();

    let started = Instant::now();
    let mut bound = SecretsBound {
        schemas: schemas.len(),
        ..SecretsBound::default()
    };
    let mut failures = Vec::new();
    for schema in schemas {
        let db = if schema == "public" {
            database.clone()
        } else {
            match Database::try_new_with_schema(database_url, "cloacina", 1, Some(schema)) {
                Ok(db) => db,
                Err(e) => {
                    error!(tenant = %schema, error = %e, "secrets not rewritten: the schema could not be opened");
                    failures.push(TenantFailure {
                        tenant: schema.to_string(),
                        error: e.to_string(),
                    });
                    continue;
                }
            }
        };
        let store = SecretStore::new(cloacina::dal::DAL::new(db));
        match store.bind_stored_rows(tenant_org_id(schema), kek).await {
            Ok(BindOutcome::NoDataKey) | Ok(BindOutcome::AlreadyBound) => {}
            Ok(BindOutcome::Rewritten { secrets, skipped }) => {
                info!(tenant = %schema, secrets, "secrets rewritten in the bound form");
                for name in &skipped {
                    warn!(
                        tenant = %schema,
                        secret = %name,
                        "secret not rewritten: it does not decrypt under the tenant's data key; \
                         left as it was, and it stays unreadable"
                    );
                }
                bound.rewritten.push(schema.to_string());
            }
            Ok(BindOutcome::Unreadable) => {
                warn!(
                    tenant = %schema,
                    "secrets not rewritten: the tenant's data key does not unwrap under this \
                     KEK; the tenant is left as it was and its secrets cannot be read"
                );
                bound.unreadable.push(schema.to_string());
            }
            Err(e) => {
                error!(tenant = %schema, error = %e, "secrets not rewritten; the schema is unchanged");
                failures.push(TenantFailure {
                    tenant: schema.to_string(),
                    error: e.to_string(),
                });
            }
        }
    }
    info!(
        schemas = bound.schemas,
        rewritten = bound.rewritten.len(),
        unreadable = bound.unreadable.len(),
        failed = failures.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "stored secrets checked for the bound form"
    );

    if failures.is_empty() {
        Ok(bound)
    } else {
        Err(StartMigrationError::Secrets {
            schemas: bound.schemas,
            failures,
        })
    }
}
