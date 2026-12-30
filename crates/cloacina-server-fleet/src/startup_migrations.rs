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
use cloacina::security::{DataKeyState, SecretStore, tenant_org_id};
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
    /// The name of the tenant.
    pub tenant: String,
    /// The text of the error.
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
        /// The number of tenant schemas that the start tried.
        tenants: usize,
        /// The schemas that failed.
        failures: Vec<TenantFailure>,
    },
    /// The check of stored secrets failed in some schemas, out of the
    /// `schemas` that the start tried (CLOACINA-T-1139).
    Secrets {
        /// The number of schemas that the check read.
        schemas: usize,
        /// The schemas that failed.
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
                "the stored secrets of {} of {schemas} schema(s) could not be checked for the \
                 bound form: {}. The server does not start until each is checked.",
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
///
/// # Errors
///
/// Returns a text with the name of the tenant when a migration or a read of the
/// schema fails.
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
///
/// # Errors
///
/// Returns a [`StartMigrationError`] when `public` or a tenant schema does not
/// migrate, or the function cannot list the tenant schemas.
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
///
/// # Errors
///
/// Returns [`StartMigrationError::Public`] when a move or the role fails.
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

/// Logs a warning for each member of a build role or a server role of 0.15
/// (CLOACINA-A-0030, point 6). It leaves out the user of this server. The new
/// roles do not get such a membership: all databases of the PostgreSQL server
/// share an old role. Thus nothing tells which deployment a membership was
/// for. Returns the members.
///
/// # Errors
///
/// Returns [`StartMigrationError`] when the function cannot list the schemas
/// or the members.
pub async fn warn_old_role_members(
    database: &Database,
    tenants: TenantSchemas<'_>,
) -> Result<Vec<cloacina::database::OldRoleMember>, StartMigrationError> {
    let schemas = schemas_with_public(database, tenants).await?;
    let members = DatabaseAdmin::new(database.clone())
        .list_old_role_members(&schemas)
        .await
        .map_err(|e| StartMigrationError::Public(e.to_string()))?;
    for found in &members {
        warn!(
            role = %found.role,
            member = %found.member,
            "a role is a member of a database role of an earlier release; this release uses \
             new roles, with the database in the name, and does not copy the membership. \
             The next minor release removes the old role: see the upgrade notes"
        );
    }
    Ok(members)
}

/// What the start check of stored secrets found (CLOACINA-T-1139).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SecretsChecked {
    /// The schemas that the check examined: `public` and each tenant schema.
    pub schemas: usize,
    /// The schemas whose data key does not unwrap in the bound form. The
    /// server refuses their secrets.
    pub unreadable: Vec<String>,
}

/// Checks that the data key of `public` and of each tenant schema unwraps in
/// the bound form (CLOACINA-T-1139). Runs after [`migrate_at_start`].
///
/// - The check reads one row of each schema and changes nothing
///   ([`cloacina::security::SecretStore::check_data_key`]).
/// - The check logs the name of each schema whose data key does not unwrap,
///   and the start goes on. The server refuses the secrets of that schema. A tenant that no
///   release from 0.13.0 to 0.15.x rewrote is such a schema.
/// - The check logs a database error in a schema and tries the other
///   schemas. Then the start fails, and names each schema that failed.
/// - With no KEK, the check can read nothing: the caller skips this function.
///
/// # Errors
///
/// Returns [`StartMigrationError::Secrets`] with each schema that the function
/// cannot read, or another [`StartMigrationError`] when it cannot list the
/// schemas.
pub async fn check_secrets_at_start(
    database: &Database,
    database_url: &str,
    tenants: TenantSchemas<'_>,
    kek: &[u8],
) -> Result<SecretsChecked, StartMigrationError> {
    let schemas = schemas_with_public(database, tenants).await?;

    let started = Instant::now();
    let mut checked = SecretsChecked {
        schemas: schemas.len(),
        ..SecretsChecked::default()
    };
    let mut failures = Vec::new();
    for schema in &schemas {
        match check_schema(database, database_url, schema, kek).await {
            Ok(DataKeyState::NoDataKey) | Ok(DataKeyState::Bound) => {}
            Ok(DataKeyState::Unreadable) => {
                warn_unreadable(schema);
                checked.unreadable.push(schema.to_string());
            }
            Err(error) => {
                error!(tenant = %schema, error = %error, "secrets not checked");
                failures.push(TenantFailure {
                    tenant: schema.to_string(),
                    error,
                });
            }
        }
    }
    info!(
        schemas = checked.schemas,
        unreadable = checked.unreadable.len(),
        failed = failures.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "stored secrets checked for the bound form"
    );

    if failures.is_empty() {
        Ok(checked)
    } else {
        Err(StartMigrationError::Secrets {
            schemas: checked.schemas,
            failures,
        })
    }
}

/// Logs a schema whose data key does not unwrap in the bound form.
fn warn_unreadable(schema: &str) {
    warn!(
        tenant = %schema,
        "secrets cannot be read: the tenant's data key does not unwrap in the bound \
         form under this KEK (a different KEK, a damaged row, or a tenant that no \
         release from 0.13.0 to 0.15.x rewrote)"
    );
}

/// `public`, then each tenant schema of `tenants`, for [`check_secrets_at_start`].
async fn schemas_with_public(
    database: &Database,
    tenants: TenantSchemas<'_>,
) -> Result<Vec<String>, StartMigrationError> {
    let tenants = match tenants {
        TenantSchemas::Named(names) => names.to_vec(),
        TenantSchemas::All => DatabaseAdmin::new(database.clone())
            .list_migrated_tenant_schemas()
            .await
            .map_err(|e| StartMigrationError::ListTenants(e.to_string()))?,
    };
    Ok(std::iter::once("public".to_string())
        .chain(tenants.into_iter().filter(|t| t != "public"))
        .collect())
}

/// Opens the schema and checks its data key, for [`check_secrets_at_start`].
async fn check_schema(
    database: &Database,
    database_url: &str,
    schema: &str,
    kek: &[u8],
) -> Result<DataKeyState, String> {
    let db = if schema == "public" {
        database.clone()
    } else {
        Database::try_new_with_schema(database_url, "cloacina", 1, Some(schema))
            .map_err(|e| format!("the schema could not be opened: {e}"))?
    };
    SecretStore::new(cloacina::dal::DAL::new(db))
        .check_data_key(tenant_org_id(schema), kek)
        .await
        .map_err(|e| e.to_string())
}
