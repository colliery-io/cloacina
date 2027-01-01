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

//! Database administration for tenants.
//!
//! This module makes and removes the database user and the schema of each
//! tenant on PostgreSQL.
//!
//! Note: the module is only available with the `postgres` feature.

pub use postgres_impl::*;

mod postgres_impl {
    use crate::database::connection::{
        Database, SchemaError, UsernameError, WriteTransaction, escape_password, schema_exists,
        validate_schema_name, validate_username,
    };
    use diesel::prelude::*;
    use rand::RngExt;

    /// The database administrator that provisions tenants.
    pub struct DatabaseAdmin {
        database: Database,
    }

    /// The configuration of a new tenant.
    pub struct TenantConfig {
        /// The schema name of the tenant (for example, "tenant_acme").
        pub schema_name: String,
        /// The name of the tenant's database user (for example, "acme_user").
        pub username: String,
        /// The password of the tenant user. An empty string makes the admin generate one.
        pub password: String,
    }

    /// The credentials that the admin returns after it makes a tenant.
    pub struct TenantCredentials {
        /// The name of the new tenant user.
        pub username: String,
        /// The password: the given one, or the generated one.
        pub password: String,
        /// The schema name of the tenant.
        pub schema_name: String,
        /// A connection string for the tenant, ready to use.
        pub connection_string: String,
    }

    /// The errors of database administration.
    #[derive(Debug, thiserror::Error)]
    pub enum AdminError {
        /// A Diesel error, for example of a failed query.
        #[error("Database error: {0}")]
        Database(#[from] diesel::result::Error),

        /// The pool gave no connection. The text holds the pool error.
        #[error("Connection pool error: {0}")]
        Pool(String),

        /// A statement or a transaction of an admin operation failed.
        #[error("SQL execution error: {message}")]
        SqlExecution {
            /// What failed, and the database error.
            message: String,
        },

        /// A name, the layout mark or the schema layout does not allow the operation.
        #[error("Invalid configuration: {message}")]
        InvalidConfig {
            /// What is wrong, in words.
            message: String,
        },

        /// The schema name is not valid.
        #[error("Invalid schema name: {0}")]
        InvalidSchema(#[from] SchemaError),

        /// The user name is not valid.
        #[error("Invalid username: {0}")]
        InvalidUsername(#[from] UsernameError),

        /// The tenant's database user exists already (CLOACINA-T-1035).
        #[error("tenant '{name}' already exists")]
        TenantExists {
            /// The name of the database user that exists.
            name: String,
        },
    }

    /// Row of the "does this role exist" check in `create_tenant`.
    #[derive(diesel::QueryableByName)]
    struct RoleCount {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }

    /// True when a Postgres error message says the object exists already.
    /// `CREATE USER` answers this when two creates of one tenant run at the
    /// same time and both pass the `pg_roles` check.
    pub(crate) fn is_already_exists_message(message: &str) -> bool {
        message.contains("already exists")
    }

    /// The error for a failed `CREATE USER` (CLOACINA-T-1035).
    pub(crate) fn create_user_error(username: &str, db_message: &str) -> AdminError {
        if is_already_exists_message(db_message) {
            AdminError::TenantExists {
                name: username.to_string(),
            }
        } else {
            AdminError::SqlExecution {
                message: format!("Failed to create user '{}': {}", username, db_message),
            }
        }
    }

    /// The refusal to make a tenant whose database user exists
    /// (CLOACINA-T-1035, CLOACINA-T-1663). When this database holds the
    /// schema, the tenant exists. When it does not, the user comes from a
    /// different place: a role belongs to the PostgreSQL server, and a
    /// dropped database leaves it. The function takes over no such role,
    /// because a different database can use it.
    fn existing_user_error(
        conn: &mut diesel::PgConnection,
        schema_name: &str,
        username: &str,
    ) -> Result<AdminError, AdminError> {
        let sql_error = |e: diesel::result::Error| AdminError::SqlExecution {
            message: format!("Failed to look up the use of user '{username}': {e}"),
        };
        if schema_exists(conn, schema_name).map_err(sql_error)? {
            return Ok(AdminError::TenantExists {
                name: username.to_string(),
            });
        }
        // PostgreSQL records the rights and the objects of a role in each
        // database of the server here. A dropped database takes its rows
        // with it. A role membership is no use by a database.
        let uses = diesel::sql_query(
            "SELECT COUNT(*) AS n FROM pg_catalog.pg_shdepend s \
             JOIN pg_catalog.pg_roles r ON r.oid = s.refobjid \
             WHERE s.refclassid = 'pg_catalog.pg_authid'::regclass \
               AND s.classid <> 'pg_catalog.pg_auth_members'::regclass \
               AND r.rolname = $1",
        )
        .bind::<diesel::sql_types::Text, _>(username.to_ascii_lowercase())
        .get_result::<RoleCount>(conn)
        .map_err(sql_error)?
        .n;
        let what = format!(
            "this database has no tenant '{schema_name}', but the database user '{username}' \
             exists on the PostgreSQL server, and all databases of a server share its users"
        );
        let message = if uses > 0 {
            format!("{what}. A database of the server uses it: choose a different name")
        } else {
            format!(
                "{what}. No database uses it. If it is left from a database that was dropped, \
                 remove the tenant '{schema_name}' to drop its roles, then create it again. \
                 If not, choose a different name"
            )
        };
        Ok(AdminError::InvalidConfig { message })
    }

    impl From<deadpool::managed::PoolError<deadpool_diesel::postgres::Manager>> for AdminError {
        fn from(err: deadpool::managed::PoolError<deadpool_diesel::postgres::Manager>) -> Self {
            AdminError::Pool(format!("{:?}", err))
        }
    }

    impl From<deadpool::managed::PoolError<deadpool_diesel::Error>> for AdminError {
        fn from(err: deadpool::managed::PoolError<deadpool_diesel::Error>) -> Self {
            AdminError::Pool(format!("{:?}", err))
        }
    }

    /// Check the name of a new tenant. The name is the tenant's schema and
    /// the name of its database user. The function refuses an invalid
    /// schema name or user name. It also refuses a reserved name: `public`,
    /// a Postgres role, or [`GLOBAL_SCHEMA`] (CLOACINA-T-1080).
    /// [`DatabaseAdmin::create_tenant`] and the tenants file
    /// (CLOACINA-T-1512) use it.
    ///
    /// # Errors
    ///
    /// Returns `AdminError::InvalidSchema` when `name` is not a valid schema name.
    /// Returns `AdminError::InvalidConfig` when `name` is `cloacina_global`.
    /// Returns `AdminError::InvalidUsername` when `name` is not a valid user name.
    pub fn validate_tenant_name(name: &str) -> Result<(), AdminError> {
        validate_schema_name(name)?;
        // CLOACINA-T-1080: the schema of the global tables is no tenant.
        if name.eq_ignore_ascii_case(GLOBAL_SCHEMA) {
            return Err(AdminError::InvalidConfig {
                message: format!(
                    "'{GLOBAL_SCHEMA}' is reserved: it holds the server's global tables"
                ),
            });
        }
        validate_username(name)?;
        Ok(())
    }

    impl DatabaseAdmin {
        /// Makes a database administrator.
        pub fn new(database: Database) -> Self {
            Self { database }
        }

        /// Makes a full tenant: the schema, the user, the grants and the migrations.
        ///
        /// When `tenant_config.password` is empty, the admin generates a random
        /// password of 32 letters and digits. The function returns the
        /// credentials to give to the tenant.
        ///
        /// All work runs in one transaction under the migration lock. The
        /// function takes the lock before the transaction starts
        /// (CLOACINA-T-1299). Two creates of one tenant at the same time make it
        /// once, and the other gets [`AdminError::TenantExists`].
        ///
        /// # Errors
        ///
        /// Returns `AdminError::InvalidSchema`, `AdminError::InvalidConfig` or `AdminError::InvalidUsername` when a name is not valid.
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::TenantExists` when the database user and the schema of the tenant exist.
        /// Returns `AdminError::InvalidConfig` when the user exists and the schema does not. A dropped
        /// database left the user, or a different database of the server uses it: the text tells which.
        /// Returns `AdminError::SqlExecution` when the migration lock, a statement or the transaction fails.
        pub async fn create_tenant(
            &self,
            tenant_config: TenantConfig,
        ) -> Result<TenantCredentials, AdminError> {
            // Validate schema name to prevent SQL injection
            // This also checks for empty strings and invalid characters
            validate_tenant_name(&tenant_config.schema_name)?;

            // Validate username to prevent SQL injection
            // This also checks for empty strings, invalid characters, and reserved names
            validate_username(&tenant_config.username)?;

            // Password logic: use provided password or generate secure one
            // Generated passwords use only safe alphanumeric characters
            let final_password = if tenant_config.password.is_empty() {
                generate_secure_password(32) // Auto-generate if none provided
            } else {
                tenant_config.password.clone() // Use admin-provided password
            };

            // Escape the password for safe SQL embedding
            // This doubles any single quotes to prevent SQL injection
            let escaped_password = escape_password(&final_password);

            // Clone values needed in the closure
            let schema_name = tenant_config.schema_name.clone();
            let username = tenant_config.username.clone();
            let escaped_password_clone = escaped_password.clone();

            // Clone again for use after the closure
            let schema_name_result = schema_name.clone();
            let username_result = username.clone();

            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;

            // Execute all tenant setup SQL in a transaction
            let txn_result = conn
                .interact(move |conn| {
                    // CLOACINA-T-1299: the migration lock is taken before the
                    // transaction starts, so two creates of one tenant run
                    // one after the other. The second one's check then sees
                    // the first one's user and answers `TenantExists`; it no
                    // longer fails on the schema the first one made.
                    take_session_migration_lock(conn)?;
                    let result =
                        conn.write_transaction::<(), AdminError, _>(|conn: &mut diesel::PgConnection| {
                            // 0. Refuse a tenant that exists (CLOACINA-T-1035).
                            // The tenant's role is the mark: the schema is
                            // made with IF NOT EXISTS, the role is not.
                            let existing = diesel::sql_query(
                                "SELECT COUNT(*) AS n FROM pg_roles WHERE rolname = $1",
                            )
                            .bind::<diesel::sql_types::Text, _>(username.to_ascii_lowercase())
                            .get_result::<RoleCount>(conn)
                            .map_err(|e| AdminError::SqlExecution {
                                message: format!("Failed to check for user '{}': {}", username, e),
                            })?;
                            if existing.n > 0 {
                                return Err(existing_user_error(conn, &schema_name, &username)?);
                            }

                            // 1. Create schema
                            let sql = format!("CREATE SCHEMA IF NOT EXISTS {}", schema_name);
                            diesel::sql_query(&sql).execute(conn).map_err(|e| {
                                AdminError::SqlExecution {
                                    message: format!(
                                        "Failed to create schema '{}': {}",
                                        schema_name, e
                                    ),
                                }
                            })?;

                            // 2. Create user with escaped password
                            // Note: username and schema_name are pre-validated as safe identifiers
                            // Password is escaped (single quotes doubled) to prevent injection
                            let sql = format!(
                                "CREATE USER {} WITH PASSWORD '{}'",
                                username, escaped_password_clone
                            );
                            diesel::sql_query(&sql)
                                .execute(conn)
                                .map_err(|e| create_user_error(&username, &e.to_string()))?;

                            // 3. Grant permissions
                            let sqls = vec![
                                format!("GRANT USAGE ON SCHEMA {} TO {}", schema_name, username),
                                format!("GRANT CREATE ON SCHEMA {} TO {}", schema_name, username),
                                format!(
                                    "GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA {} TO {}",
                                    schema_name, username
                                ),
                                format!(
                                    "GRANT ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA {} TO {}",
                                    schema_name, username
                                ),
                                format!(
                                "ALTER DEFAULT PRIVILEGES IN SCHEMA {} GRANT ALL ON TABLES TO {}",
                                schema_name, username
                            ),
                                format!(
                            "ALTER DEFAULT PRIVILEGES IN SCHEMA {} GRANT ALL ON SEQUENCES TO {}",
                            schema_name, username
                        ),
                            ];

                            for sql in sqls {
                                diesel::sql_query(&sql).execute(conn).map_err(|e| {
                                    AdminError::SqlExecution {
                                        message: format!("Failed to grant permissions: {}", e),
                                    }
                                })?;
                            }

                            // 4. Run migrations in the schema.
                            //
                            // SET LOCAL: the search_path change must die with this
                            // transaction. This connection belongs to the shared
                            // admin pool — a session-level SET here poisoned every
                            // later checkout, scattering admin writes (api_keys!)
                            // into whatever tenant schema was created last. Found
                            // by the CLOACINA-T-0645 TS contract suite.
                            let set_path_sql =
                                format!("SET LOCAL search_path TO {}, public", schema_name);
                            diesel::sql_query(&set_path_sql)
                                .execute(conn)
                                .map_err(|e| AdminError::SqlExecution {
                                    message: format!("Failed to set search_path: {}", e),
                                })?;

                            // Under the migration lock (CLOACINA-T-1042).
                            // This is inside the transaction of the tenant
                            // creation: the lock is held until it ends.
                            crate::database::migration_lock::run_pending_postgres_migrations_locked(conn)
                                .map_err(|e| AdminError::SqlExecution {
                                    message: format!("Failed to run migrations: {}", e),
                                })?;

                            // 5. The tenant's build role (CLOACINA-T-1063),
                            // still under the migration lock. A role that is
                            // there comes from a dropped database, or from a
                            // tenant that a server of 0.15 removed: it can
                            // have a password (CLOACINA-A-0030, point 4).
                            let build = ensure_build_role_in(conn, &schema_name)?;
                            if !build.made {
                                run_sql(
                                    conn,
                                    &format!("ALTER ROLE \"{}\" PASSWORD NULL", build.name),
                                )?;
                            }

                            // 6. The role of the server's pool for the tenant
                            // (CLOACINA-T-1080).
                            ensure_server_role_in(conn, &schema_name)?;

                            Ok(())
                        });
                    // Defense in depth: SET LOCAL above scopes the change to
                    // the transaction, but never let a pooled admin connection
                    // escape with a tenant search_path under any code path.
                    let _ = diesel::sql_query("SET search_path TO public").execute(conn);
                    let released = release_session_migration_lock(conn);
                    result?;
                    released
                })
                .await
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Transaction failed: {}", e),
                })?;
            // Propagate tenant-setup SQL failures. The previous shape bound
            // this inner result to `_`, so a failed schema create / migration
            // run still returned Ok(credentials) for a half-created tenant.
            txn_result?;

            // Return credentials for admin to share with tenant
            let connection_string = self.build_connection_string(&username_result, &final_password);

            Ok(TenantCredentials {
                username: username_result,
                password: final_password, // Either provided or generated
                schema_name: schema_name_result,
                connection_string,
            })
        }

        /// Removes a tenant: its rows in the admin schema, its schema and its
        /// user.
        ///
        /// WARNING: This function deletes all data in the tenant's schema. You cannot get it back.
        ///
        /// All work runs in one transaction. A failure leaves the tenant as it
        /// was, and the error goes to the caller (CLOACINA-T-1068). Each
        /// statement can run again: a second call after a failure finishes
        /// the removal. A call for a tenant that does not exist returns `Ok`.
        ///
        /// First, the function deletes the rows of the tenant (`schema_name`)
        /// in the admin schema, see `TENANT_ROWS` (CLOACINA-T-1095). These
        /// are its API keys and their sessions, accounts, agent limits, pools
        /// and rows, signing keys and the rest. The function skips a table
        /// that the admin schema does not have. The audit rows stay. While
        /// the schema exists, the function adds one `tenant.removed` row for
        /// the tenant. The tenant's own audit reads give only the rows after it.
        ///
        /// `REMOVE_LOCK_TIMEOUT` limits each lock wait. A lock that a
        /// different connection holds in the schema ends the call with an
        /// error, not with a wait that has no end. Before that, the function
        /// runs the transaction again, `REMOVE_TRIES` times in all. It does
        /// the same after a deadlock (CLOACINA-T-1776). A second server runs
        /// the tenant until its next runner pass, and its transactions are
        /// short.
        ///
        /// # Errors
        ///
        /// Returns `AdminError::InvalidSchema` or `AdminError::InvalidUsername` when a name is not valid.
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when a statement or the transaction fails.
        /// A lock wait that goes past `REMOVE_LOCK_TIMEOUT` in each try is such a failure.
        pub async fn remove_tenant(
            &self,
            schema_name: &str,
            username: &str,
        ) -> Result<(), AdminError> {
            // Validate inputs to prevent SQL injection
            validate_schema_name(schema_name)?;
            validate_username(username)?;

            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;
            let schema_name = schema_name.to_string();
            let username = username.to_string();
            let org_id = crate::tenant_org::tenant_org_id(&schema_name).0;

            let txn_result = conn
                .interact(move |conn| {
                    let mut tried = 1;
                    loop {
                        let result = conn.write_transaction::<(), AdminError, _>(|conn| {
                            remove_tenant_in_transaction(conn, &schema_name, &username, org_id)
                        });
                        match result {
                            Err(e) if tried < REMOVE_TRIES && lost_a_lock(&e) => {
                                tracing::warn!(
                                    tenant = %schema_name,
                                    tried,
                                    error = %e,
                                    "tenant removal: another connection has a lock in the \
                                     schema; trying again"
                                );
                                tried += 1;
                            }
                            result => return result,
                        }
                    }
                })
                .await
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Transaction failed: {}", e),
                })?;
            // The result of the transaction is the result of the removal.
            // The previous shape bound it to `_`, so a drop that Postgres
            // refused still answered `Ok`.
            txn_result
        }

        /// Builds the tenant's connection string, ready to use.
        ///
        /// The function takes the host, the port and the database from the
        /// endpoint of the admin pool. It puts in only the tenant's
        /// credentials (CLOACINA-T-0888).
        ///
        /// The `postgresql://{user}:{pass}@localhost:5432/cloacina` form is
        /// only a fallback. This module needs the `postgres` feature, so the
        /// endpoint is always present. The fallback does not panic: at this
        /// point the schema and the role are already committed. A string that
        /// can be wrong is better than a failed tenant create.
        fn build_connection_string(&self, username: &str, password: &str) -> String {
            self.database
                .tenant_connection_string(username, password)
                .unwrap_or_else(|| {
                    format!(
                        "postgresql://{}:{}@localhost:5432/cloacina",
                        username, password
                    )
                })
        }

        /// Lists the tenant schemas: each schema that is not a system schema,
        /// `public` or `cloacina_global`.
        ///
        /// # Errors
        ///
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when the query fails.
        pub async fn list_tenant_schemas(&self) -> Result<Vec<String>, AdminError> {
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;

            let schemas: Vec<String> = conn
                .interact(|conn| {
                    use diesel::prelude::*;

                    #[derive(diesel::QueryableByName)]
                    struct SchemaRow {
                        #[diesel(sql_type = diesel::sql_types::Text)]
                        nspname: String,
                    }

                    diesel::sql_query(
                        "SELECT nspname::text FROM pg_catalog.pg_namespace \
                         WHERE nspname NOT LIKE 'pg_%' \
                         AND nspname NOT IN ('information_schema', 'public', 'cloacina_global') \
                         ORDER BY nspname",
                    )
                    .load::<SchemaRow>(conn)
                    .map(|rows| rows.into_iter().map(|r| r.nspname).collect())
                })
                .await
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Failed to list schemas: {}", e),
                })?
                .map_err(|e: diesel::result::Error| AdminError::SqlExecution {
                    message: format!("Failed to query schemas: {}", e),
                })?;

            Ok(schemas)
        }

        /// The tenant schemas that hold migrations: each non-system schema
        /// with a `__diesel_schema_migrations` table (CLOACINA-T-1056).
        ///
        /// `create_tenant` makes that table in the transaction that makes the
        /// schema, so every tenant has it. A schema without it is not a
        /// tenant of this server (another application's schema in the same
        /// database) and is not in the list.
        ///
        /// # Errors
        ///
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when the query fails.
        pub async fn list_migrated_tenant_schemas(&self) -> Result<Vec<String>, AdminError> {
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;

            conn.interact(|conn| {
                diesel::sql_query(
                    "SELECT n.nspname::text AS nspname \
                     FROM pg_catalog.pg_namespace n \
                     JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
                     WHERE c.relname = '__diesel_schema_migrations' \
                     AND c.relkind = 'r' \
                     AND n.nspname NOT LIKE 'pg_%' \
                     AND n.nspname NOT IN ('information_schema', 'public') \
                     ORDER BY n.nspname",
                )
                .load::<SchemaName>(conn)
                .map(|rows| rows.into_iter().map(|r| r.nspname).collect())
            })
            .await
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to list schemas: {}", e),
            })?
            .map_err(|e: diesel::result::Error| AdminError::SqlExecution {
                message: format!("Failed to query schemas: {}", e),
            })
        }

        /// Whether `schema_name` holds migrations: a schema with a
        /// `__diesel_schema_migrations` table, as in
        /// [`Self::list_migrated_tenant_schemas`] (CLOACINA-T-1093).
        ///
        /// # Errors
        ///
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when the query fails.
        pub async fn is_migrated_tenant_schema(
            &self,
            schema_name: &str,
        ) -> Result<bool, AdminError> {
            // A bound parameter: any name is safe here, and a name that is
            // no schema is `false`.
            let schema_name = schema_name.to_string();
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;

            conn.interact(move |conn| {
                diesel::sql_query(
                    "SELECT n.nspname::text AS nspname \
                     FROM pg_catalog.pg_namespace n \
                     JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
                     WHERE c.relname = '__diesel_schema_migrations' \
                     AND c.relkind = 'r' \
                     AND n.nspname = $1",
                )
                .bind::<diesel::sql_types::Text, _>(schema_name)
                .load::<SchemaName>(conn)
                .map(|rows| !rows.is_empty())
            })
            .await
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to look up the schema: {}", e),
            })?
            .map_err(|e: diesel::result::Error| AdminError::SqlExecution {
                message: format!("Failed to query the schema: {}", e),
            })
        }

        /// Runs the pending migrations of one tenant schema, under the
        /// migration lock (CLOACINA-T-1056). Returns how many ran: zero when
        /// the schema is up to date, or when another process applied them
        /// while this one waited for the lock.
        ///
        /// All work runs in one transaction: the function applies all pending
        /// migrations of the schema or none. A failure leaves the schema as it was.
        /// The `search_path` change is `SET LOCAL` and ends with the
        /// transaction: the connection belongs to the shared admin pool.
        ///
        /// # Errors
        ///
        /// Returns `AdminError::InvalidSchema` when `schema_name` is not a valid schema name.
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when a migration, a role statement or the transaction fails.
        pub async fn migrate_tenant_schema(&self, schema_name: &str) -> Result<usize, AdminError> {
            validate_schema_name(schema_name)?;
            let schema_name = schema_name.to_string();

            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;

            conn.interact(move |conn| {
                let result = conn.write_transaction::<usize, AdminError, _>(
                    |conn: &mut diesel::PgConnection| {
                        let set_path_sql =
                            format!("SET LOCAL search_path TO {}, public", schema_name);
                        diesel::sql_query(&set_path_sql)
                            .execute(conn)
                            .map_err(|e| AdminError::SqlExecution {
                                message: format!("Failed to set search_path: {}", e),
                            })?;
                        let ran =
                            crate::database::migration_lock::run_pending_postgres_migrations_locked(
                                conn,
                            )
                            .map_err(|e| AdminError::SqlExecution { message: e })?;
                        // The build role and its grants follow each
                        // migration, whatever role ran it (CLOACINA-T-1063).
                        ensure_build_role_in(conn, &schema_name)?;
                        // So does the server role (CLOACINA-T-1080). A tenant
                        // made before it gets it here, at the next start.
                        ensure_server_role_in(conn, &schema_name)?;
                        Ok(ran)
                    },
                );
                // As in `create_tenant`: a pooled admin connection never
                // leaves with a tenant search_path.
                let _ = diesel::sql_query("SET search_path TO public").execute(conn);
                result
            })
            .await
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Transaction failed: {}", e),
            })?
        }
    }

    /// The tables a tenant's compiler uses, all in the tenant's own schema,
    /// and the verbs its build role gets on each (CLOACINA-T-1063). The role
    /// gets nothing more: no other table, no `CREATE`, no default privileges.
    ///
    /// A table that a later migration adds for the compiler is one more line
    /// here: the server gives the grants again after each migration.
    pub const BUILD_ROLE_GRANTS: &[(&str, &str)] = &[
        ("workflow_packages", "SELECT, UPDATE"),
        // CLOACINA-T-1777: a build is an entry of the package catalog. Its
        // blobs are rows of `workflow_registry`.
        ("workflow_registry", "SELECT, INSERT"),
        ("catalog_packages", "SELECT, INSERT, UPDATE"),
        ("catalog_versions", "SELECT, INSERT, UPDATE"),
        ("package_providers", "SELECT, INSERT, DELETE"),
        ("package_artifacts", "SELECT, INSERT, DELETE"),
        // The compiler's schema check at start reads which migrations are
        // applied and which release wrote the schema (CLOACINA-T-1087).
        ("__diesel_schema_migrations", "SELECT"),
        ("cloacina_schema_release", "SELECT"),
    ];

    /// The one column that the build role updates in a table where it updates
    /// no other column. A second put of a blob changes only its time
    /// (CLOACINA-T-1777).
    const BUILD_ROLE_UPDATE_COLUMN: (&str, &str) = ("workflow_registry", "stored_at");

    /// One of the two roles that a tenant has beside its user.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum TenantRole {
        /// The login of the tenant's builds (CLOACINA-T-1063).
        Build,
        /// The role of the server's pool for the tenant (CLOACINA-T-1080).
        Server,
    }

    impl TenantRole {
        /// The part of the role name that tells the two apart.
        fn suffix(self) -> &'static str {
            match self {
                Self::Build => "build",
                Self::Server => "server",
            }
        }

        /// The start of a tenant name in the short form of a role name: what
        /// `$<suffix>$` and 16 hex digits leave of 63 bytes. That is 40
        /// characters for the build role and 39 for the server role.
        fn short_start(self, name: &str) -> &str {
            let keep = MAX_ROLE_NAME - 2 - self.suffix().len() - 16;
            &name[..name.len().min(keep)]
        }

        /// The short form: the start of the tenant name, `$<suffix>$` and 16
        /// hex digits of the SHA-256 of `hashed`.
        fn short_name(self, name: &str, hashed: &[u8]) -> String {
            use sha2::Digest;
            let digest = hex::encode(&sha2::Sha256::digest(hashed)[..8]);
            format!("{}${}${digest}", self.short_start(name), self.suffix())
        }

        /// The name of the role in the database `database` (CLOACINA-A-0030).
        fn name(self, schema_name: &str, database: &str) -> String {
            let name = schema_name.to_lowercase();
            let plain = format!("{name}${}${database}", self.suffix());
            if plain.len() <= MAX_ROLE_NAME && database.chars().all(is_plain_database_char) {
                return plain;
            }
            let hashed = [name.as_bytes(), &[0], database.as_bytes()].concat();
            self.short_name(&name, &hashed)
        }

        /// The name of the role in 0.15 and before: with no database
        /// (CLOACINA-A-0030, point 4). A server of that release uses it, so
        /// it stays with its rights.
        fn old_name(self, schema_name: &str) -> String {
            let name = schema_name.to_lowercase();
            let plain = format!("{name}${}", self.suffix());
            if plain.len() <= MAX_ROLE_NAME {
                plain
            } else {
                self.short_name(&name, name.as_bytes())
            }
        }
    }

    /// The longest role name that PostgreSQL keeps, in bytes.
    const MAX_ROLE_NAME: usize = 63;

    /// A character that a database name can have in the plain form of a role
    /// name (CLOACINA-A-0030, point 1).
    fn is_plain_database_char(c: char) -> bool {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
    }

    /// The name of a tenant's build role (CLOACINA-T-1063) in one database:
    /// `<tenant>$build$<database>`, with the tenant in lower case. A tenant
    /// name cannot hold `$`, so no tenant role has this name. `public` gets
    /// `public$build$<database>`.
    ///
    /// A role belongs to the PostgreSQL server and not to one database. The
    /// database in the name keeps two databases of a server apart
    /// (CLOACINA-A-0030). `database` is what `current_database()` answers,
    /// see [`Database::database_name`].
    ///
    /// The name has a short form when it is longer than 63 bytes. It also has
    /// one when the database name holds a character other than `a-z`, `0-9`,
    /// `_` and `-`. The short form is the first 40 characters of the tenant,
    /// `$build$` and 16 hex digits. The digits are the start of the SHA-256 of
    /// the tenant, a zero byte and the database.
    ///
    /// The caller passes a schema name that is already checked.
    pub fn build_role_name(schema_name: &str, database: &str) -> String {
        TenantRole::Build.name(schema_name, database)
    }

    /// The name of the role of a tenant's server pool (CLOACINA-T-1080) in
    /// one database: `<tenant>$server$<database>`. The rules are those of
    /// [`build_role_name`]. The short form has the first 39 characters of the
    /// tenant. No tenant role has this name: a tenant name cannot hold `$`.
    ///
    /// The caller passes a schema name that is already checked.
    pub fn server_role_name(schema_name: &str, database: &str) -> String {
        TenantRole::Server.name(schema_name, database)
    }

    /// Opens the pool of a tenant's schema the same way as the server
    /// (CLOACINA-T-1223). The pool uses the admin URL and the search path of
    /// the tenant's schema. At each checkout it runs
    /// `SET ROLE "<tenant>$server$<database>"` (CLOACINA-T-1080). Thus a query
    /// reaches only the tenant's tables.
    ///
    /// The function connects one time, to ask the database for its name: the
    /// role name holds it (CLOACINA-A-0030). It checks the tenant name as a
    /// schema name. The pool does not migrate the schema.
    ///
    /// # Errors
    ///
    /// Returns a `DatabaseError` when the URL does not parse, or names no backend of this build.
    /// It also returns a `DatabaseError` when `tenant` is not a valid schema name, or when the pool cannot start.
    /// Returns `DatabaseError::PoolCreation` when the database does not give its name.
    /// Returns `DatabaseError::InvalidRole` when the server role name is not valid.
    pub async fn open_tenant_database(
        database_url: &str,
        tenant: &str,
        max_size: u32,
    ) -> Result<Database, crate::database::connection::DatabaseError> {
        let pool = Database::try_new_with_schema(database_url, "cloacina", max_size, Some(tenant))?;
        let database = pool.database_name().await?;
        pool.with_session_role(&server_role_name(tenant, &database))
    }

    /// A schema that can have a build role: a tenant schema, or `public`.
    fn validate_build_schema(schema_name: &str) -> Result<(), AdminError> {
        if schema_name == "public" {
            return Ok(());
        }
        validate_schema_name(schema_name)?;
        Ok(())
    }

    /// A build role and the password the server just gave it. The password
    /// is in no log and no `Debug` output.
    pub struct BuildCredential {
        /// The name of the build role.
        pub role: String,
        /// The new password of the build role, 32 random letters and digits.
        pub password: String,
    }

    impl std::fmt::Debug for BuildCredential {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("BuildCredential")
                .field("role", &self.role)
                .field("password", &"<redacted>")
                .finish()
        }
    }

    #[derive(diesel::QueryableByName)]
    struct TablePresent {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        present: bool,
    }

    /// Takes the migration lock for the rest of the transaction
    /// (CLOACINA-T-1042). One session can take it again.
    fn take_migration_lock(conn: &mut diesel::PgConnection) -> Result<(), AdminError> {
        diesel::sql_query("SELECT pg_advisory_xact_lock($1)")
            .bind::<diesel::sql_types::BigInt, _>(
                crate::database::migration_lock::MIGRATION_LOCK_KEY,
            )
            .execute(conn)
            .map(|_| ())
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to take the migration lock: {}", e),
            })
    }

    #[derive(diesel::QueryableByName)]
    struct Unlocked {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        unlocked: bool,
    }

    /// Takes the migration lock for the session, outside any transaction
    /// (CLOACINA-T-1295). The transaction that follows starts after the
    /// previous holder's commit, so it reads the catalog as that commit left
    /// it. [`release_session_migration_lock`] gives it back.
    fn take_session_migration_lock(conn: &mut diesel::PgConnection) -> Result<(), AdminError> {
        diesel::sql_query("SELECT pg_advisory_lock($1)")
            .bind::<diesel::sql_types::BigInt, _>(
                crate::database::migration_lock::MIGRATION_LOCK_KEY,
            )
            .execute(conn)
            .map(|_| ())
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to take the migration lock: {}", e),
            })
    }

    /// Gives back the lock of [`take_session_migration_lock`].
    fn release_session_migration_lock(conn: &mut diesel::PgConnection) -> Result<(), AdminError> {
        let row = diesel::sql_query("SELECT pg_advisory_unlock($1) AS unlocked")
            .bind::<diesel::sql_types::BigInt, _>(
                crate::database::migration_lock::MIGRATION_LOCK_KEY,
            )
            .get_result::<Unlocked>(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to release the migration lock: {}", e),
            })?;
        if row.unlocked {
            Ok(())
        } else {
            Err(AdminError::SqlExecution {
                message: "Failed to release the migration lock: the session did not hold it"
                    .to_string(),
            })
        }
    }

    /// Makes the build role of `schema_name` if it is absent and gives it the
    /// grants of [`BUILD_ROLE_GRANTS`] on each of those tables that exists
    /// (CLOACINA-T-1063). It also gives the grant of
    /// [`BUILD_ROLE_UPDATE_COLUMN`] when that column exists. Safe to run again. Runs inside a transaction that
    /// holds the migration lock, so two servers never grant at once. Then
    /// [`clear_other_names_in`] runs for the build role.
    fn ensure_build_role_in(
        conn: &mut diesel::PgConnection,
        schema_name: &str,
    ) -> Result<EnsuredRole, AdminError> {
        let database = current_database(conn)?;
        let role = build_role_name(schema_name, &database);
        let existing = diesel::sql_query("SELECT COUNT(*) AS n FROM pg_roles WHERE rolname = $1")
            .bind::<diesel::sql_types::Text, _>(&role)
            .get_result::<RoleCount>(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to check for role '{}': {}", role, e),
            })?;
        if existing.n == 0 {
            // No password: no one logs in until the server sets one.
            let sql = format!("CREATE ROLE \"{}\" LOGIN NOINHERIT", role);
            diesel::sql_query(&sql)
                .execute(conn)
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Failed to create role '{}': {}", role, e),
                })?;
            tracing::info!(tenant = %schema_name, %role, "build role made");
        }
        let mut grants = vec![format!(
            "GRANT USAGE ON SCHEMA {} TO \"{}\"",
            schema_name, role
        )];
        for (table, verbs) in BUILD_ROLE_GRANTS {
            let qualified = format!("{}.{}", schema_name, table);
            let present = diesel::sql_query("SELECT to_regclass($1) IS NOT NULL AS present")
                .bind::<diesel::sql_types::Text, _>(&qualified)
                .get_result::<TablePresent>(conn)
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Failed to look up table '{}': {}", qualified, e),
                })?
                .present;
            if present {
                grants.push(format!("GRANT {} ON {} TO \"{}\"", verbs, qualified, role));
            }
        }
        let (table, column) = BUILD_ROLE_UPDATE_COLUMN;
        let qualified = format!("{}.{}", schema_name, table);
        let present = diesel::sql_query(
            "SELECT EXISTS (SELECT 1 FROM pg_attribute \
             WHERE attrelid = to_regclass($1) AND attname = $2 AND NOT attisdropped) AS present",
        )
        .bind::<diesel::sql_types::Text, _>(&qualified)
        .bind::<diesel::sql_types::Text, _>(column)
        .get_result::<TablePresent>(conn)
        .map_err(|e| AdminError::SqlExecution {
            message: format!("Failed to look up column '{}.{}': {}", qualified, column, e),
        })?
        .present;
        if present {
            grants.push(format!(
                "GRANT UPDATE ({}) ON {} TO \"{}\"",
                column, qualified, role
            ));
        }
        for sql in grants {
            diesel::sql_query(&sql)
                .execute(conn)
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Failed to grant to role '{}': {}", role, e),
                })?;
        }
        clear_other_names_in(conn, TenantRole::Build, schema_name, &database)?;
        Ok(EnsuredRole {
            name: role,
            made: existing.n == 0,
        })
    }

    /// What [`ensure_build_role_in`] found or made.
    struct EnsuredRole {
        /// The name of the role in this database.
        name: String,
        /// True when the call made the role.
        made: bool,
    }

    #[derive(diesel::QueryableByName)]
    struct RoleName {
        #[diesel(sql_type = diesel::sql_types::Text)]
        name: String,
    }

    /// The name of the database of the connection. The role names hold it
    /// (CLOACINA-A-0030). It is not the name in the URL: a pooler can use a
    /// different one.
    fn current_database(conn: &mut diesel::PgConnection) -> Result<String, AdminError> {
        diesel::sql_query("SELECT current_database()::text AS name")
            .get_result::<RoleName>(conn)
            .map(|row| row.name)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to read the name of the database: {e}"),
            })
    }

    /// The rows of `pg_shdepend` for the role `r` in the database of the
    /// connection. They hold its rights and its objects there, and its rights
    /// on the database.
    const ROLE_USE_HERE: &str = "FROM pg_catalog.pg_shdepend s \
         WHERE s.refclassid = 'pg_catalog.pg_authid'::regclass AND s.refobjid = r.oid \
           AND (s.dbid = (SELECT oid FROM pg_catalog.pg_database \
                          WHERE datname = current_database()) \
                OR (s.classid = 'pg_catalog.pg_database'::regclass \
                    AND s.objid = (SELECT oid FROM pg_catalog.pg_database \
                                   WHERE datname = current_database())))";

    /// Takes the rights in this database away from each role of `kind` of
    /// `schema_name` that holds the name of a different database
    /// (CLOACINA-A-0030, point 2). Then it tries to drop that role.
    ///
    /// Such a role has rights here after a rename of the database, or in a
    /// copy of it (`CREATE DATABASE ... TEMPLATE`, a restore under a
    /// different name). PostgreSQL refuses the drop when a different database
    /// uses the role, and the role stays. The function does not touch a role
    /// with no right here. It also does not touch the names with no database,
    /// which a server of 0.15 uses.
    fn clear_other_names_in(
        conn: &mut diesel::PgConnection,
        kind: TenantRole,
        schema_name: &str,
        database: &str,
    ) -> Result<(), AdminError> {
        let sql_error = |e: diesel::result::Error| AdminError::SqlExecution {
            message: format!("Failed to look up the other roles of '{schema_name}': {e}"),
        };
        let tenant = schema_name.to_lowercase();
        let own = kind.name(schema_name, database);
        let starts = [
            format!("{tenant}${}$", kind.suffix()),
            format!("{}${}$", kind.short_start(&tenant), kind.suffix()),
        ];
        let mut others = diesel::sql_query(format!(
            "SELECT r.rolname::text AS name FROM pg_catalog.pg_roles r \
             WHERE (starts_with(r.rolname::text, $1) OR starts_with(r.rolname::text, $2)) \
               AND r.rolname::text <> $3 AND EXISTS (SELECT 1 {ROLE_USE_HERE}) ORDER BY 1"
        ))
        .bind::<diesel::sql_types::Text, _>(&starts[0])
        .bind::<diesel::sql_types::Text, _>(&starts[1])
        .bind::<diesel::sql_types::Text, _>(&own)
        .load::<RoleName>(conn)
        .map_err(sql_error)?;
        if others.is_empty() {
            return Ok(());
        }
        // Two long tenant names can have one start, and an old long name has
        // the shape of a new one. So the names that this release or 0.15
        // gives to a schema of this database are not other names.
        let known: std::collections::HashSet<String> =
            diesel::sql_query("SELECT nspname::text AS name FROM pg_catalog.pg_namespace")
                .load::<RoleName>(conn)
                .map_err(sql_error)?
                .iter()
                .flat_map(|schema| {
                    [
                        kind.name(&schema.name, database),
                        kind.old_name(&schema.name),
                    ]
                })
                .collect();
        others.retain(|role| {
            let end = role.name.rsplit('$').next().unwrap_or_default();
            !known.contains(&role.name) && end.chars().all(is_plain_database_char)
        });
        for role in others {
            clear_role_in(conn, &role.name)?;
        }
        Ok(())
    }

    #[derive(diesel::QueryableByName)]
    struct Grantee {
        /// The object as `REVOKE ALL ON` takes it. `None` for a right of a
        /// kind that the product never gives.
        #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
        object: Option<String>,
    }

    /// The objects of this database on which `role` has a right, and those that
    /// it owns.
    fn uses_of_role_in(
        conn: &mut diesel::PgConnection,
        role: &str,
    ) -> Result<Vec<Grantee>, AdminError> {
        let uses = format!(
            "SELECT DISTINCT CASE s.classid \
               WHEN 'pg_catalog.pg_class'::regclass THEN (SELECT \
                 CASE c.relkind WHEN 'S' THEN 'SEQUENCE ' ELSE 'TABLE ' END \
                 || format('%I.%I', n.nspname, c.relname) \
                 FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE c.oid = s.objid) \
               WHEN 'pg_catalog.pg_namespace'::regclass THEN (SELECT \
                 'SCHEMA ' || quote_ident(nspname) \
                 FROM pg_catalog.pg_namespace WHERE oid = s.objid) \
               WHEN 'pg_catalog.pg_proc'::regclass THEN \
                 'ROUTINE ' || s.objid::regprocedure::text \
               WHEN 'pg_catalog.pg_type'::regclass THEN 'TYPE ' || s.objid::regtype::text \
               WHEN 'pg_catalog.pg_database'::regclass THEN (SELECT \
                 'DATABASE ' || quote_ident(datname) \
                 FROM pg_catalog.pg_database WHERE oid = s.objid) \
               END AS object \
             FROM pg_catalog.pg_roles r, LATERAL (SELECT s.* {ROLE_USE_HERE}) s \
             WHERE r.rolname = $1"
        );
        diesel::sql_query(uses)
            .bind::<diesel::sql_types::Text, _>(role)
            .load::<Grantee>(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to read the rights of role '{role}': {e}"),
            })
    }

    /// Takes each right of `role` in this database away, then tries to drop
    /// the role. A right or a role that PostgreSQL does not let go stays, and
    /// a log line says so: it does not fail the caller.
    fn clear_role_in(conn: &mut diesel::PgConnection, role: &str) -> Result<(), AdminError> {
        for object in uses_of_role_in(conn, role)?
            .into_iter()
            .filter_map(|row| row.object)
        {
            revoke_all_on(conn, &object, role);
        }
        let left = uses_of_role_in(conn, role)?.len();
        if left > 0 {
            tracing::warn!(
                %role,
                objects = left,
                "a role of a different database still has rights or objects in this database: \
                 take them away by hand"
            );
            return Ok(());
        }
        match try_statement(conn, &format!("DROP ROLE \"{role}\"")) {
            Ok(()) => tracing::info!(%role, "role of a different name of this database dropped"),
            Err(reason) => tracing::info!(
                %role,
                %reason,
                "a role of a different database has no rights in this database now; the role stays"
            ),
        }
        Ok(())
    }

    fn revoke_all_on(conn: &mut diesel::PgConnection, object: &str, role: &str) {
        let sql = format!("REVOKE ALL ON {object} FROM \"{role}\" CASCADE");
        if let Err(error) = try_statement(conn, &sql) {
            tracing::warn!(%role, %object, %error, "a right of a role of a different database stays");
        }
    }

    /// Runs one statement in a savepoint, so a failure leaves the
    /// transaction of the caller usable.
    fn try_statement(
        conn: &mut diesel::PgConnection,
        sql: &str,
    ) -> Result<(), diesel::result::Error> {
        conn.write_transaction(|conn| diesel::sql_query(sql).execute(conn).map(|_| ()))
    }

    /// Drops the roles that 0.15 made for the tenant, when no database uses
    /// them (CLOACINA-A-0030, point 4). A role that PostgreSQL does not drop
    /// stays, and a log line gives the reason.
    fn drop_old_roles_in(conn: &mut diesel::PgConnection, schema_name: &str) {
        for kind in [TenantRole::Build, TenantRole::Server] {
            let role = kind.old_name(schema_name);
            if let Err(reason) = try_statement(conn, &format!("DROP ROLE IF EXISTS \"{role}\"")) {
                tracing::warn!(
                    tenant = %schema_name,
                    %role,
                    %reason,
                    "the role of an earlier release stays after the tenant is removed"
                );
            }
        }
    }

    /// The tables that a tenant's server pool reads and writes, in the
    /// tenant's own schema (CLOACINA-T-1080). Its role gets
    /// [`SERVER_ROLE_VERBS`] on each, `USAGE` on their sequences and `USAGE`
    /// on the schema: no other table, no `CREATE`, no default privileges.
    /// The list is the same for every tenant, `public` included.
    ///
    /// The global tables ([`SERVER_GLOBAL_TABLES`]) are not here: they are in
    /// the schema [`GLOBAL_SCHEMA`], and the server reads them through the
    /// admin pool only. `delivery_outbox` is here for the schema's own copy:
    /// the run-finished notices of the tenant's executions. The global outbox is
    /// `cloacina_global.delivery_outbox`. The reactor state, the firings and
    /// the reactor subscriptions of a tenant are in its own schema.
    ///
    /// A table that a later migration adds is one more line here, in
    /// [`SERVER_GLOBAL_TABLES`] or in [`SERVER_BOOKKEEPING_TABLES`]. The server
    /// gives the grants again after each migration. A test fails on a table
    /// in no list.
    pub const SERVER_ROLE_TABLES: &[&str] = &[
        "accumulator_boundaries",
        "accumulator_checkpoints",
        // CLOACINA-T-1777: the package catalog of the tenant.
        "catalog_packages",
        "catalog_versions",
        "contexts",
        "delivery_outbox",
        "execution_events",
        "package_artifacts",
        "package_providers",
        "package_signatures",
        "priority_grants",
        // CLOACINA-T-1379: the stored checkpoint of each reactor on an agent.
        "reactor_checkpoints",
        "reactor_firings",
        "reactor_state",
        "reactor_trigger_subscriptions",
        "recovery_events",
        "schedule_executions",
        "schedules",
        "secrets",
        "state_accumulator_buffers",
        "task_attempt_errors",
        "task_attempt_outputs",
        "task_execution_metadata",
        "task_executions",
        "tenant_data_keys",
        "workflow_execution_package_pins",
        "workflow_executions",
        "workflow_packages",
        "workflow_registry",
        // CLOACINA-T-1518: the workflow secrets of the tenant (names only).
        "workflow_secret_refs",
    ];

    /// The verbs of the server role on each table of [`SERVER_ROLE_TABLES`].
    pub const SERVER_ROLE_VERBS: &str = "SELECT, INSERT, UPDATE, DELETE";

    /// The schema of the global tables (CLOACINA-T-1080). A tenant cannot
    /// have this name.
    pub const GLOBAL_SCHEMA: &str = "cloacina_global";

    /// The table in [`GLOBAL_SCHEMA`] whose one row says which release last
    /// moved the global tables (CLOACINA-T-1080): `id = 1`, `written_by`,
    /// `moved_at`. The release check of the schema (CLOACINA-T-1087) reads
    /// `written_by` before the move.
    pub const GLOBAL_LAYOUT_TABLE: &str = "cloacina_global_layout";

    /// The global tables (CLOACINA-T-1080): rows of every tenant, read and
    /// written by the server through the admin pool only. On a server they
    /// are in [`GLOBAL_SCHEMA`]; the server's start moves them there from
    /// `public` ([`DatabaseAdmin::split_global_schema`]). Every schema that
    /// the migrations made has a copy of each; no server role reaches one.
    /// `delivery_outbox` is not here: its global rows move to
    /// `cloacina_global.delivery_outbox`, and each schema keeps its own copy.
    pub const SERVER_GLOBAL_TABLES: &[&str] = &[
        "agent_capacity_limits",
        "agent_desired_counts",
        "agent_pool_scale",
        "agent_pools",
        "api_keys",
        "audit_events",
        // CLOACINA-T-1172: the agents' one-time public secret keys.
        "fleet_agent_keys",
        "fleet_agents",
        "fleet_result_inbox",
        "key_trust_acls",
        "local_accounts",
        "login_throttle",
        "oidc_login_flows",
        "oidc_sessions",
        // CLOACINA-T-1317: the owner agent and epoch of each reactor. The
        // reactor's checkpoint is not here: `reactor_checkpoints` is a
        // tenant table (CLOACINA-T-1379).
        "reactor_assignments",
        "reactor_owner_addresses",
        "signing_keys",
        // CLOACINA-T-1513: what the tenants file declares.
        "tenant_declarations",
        // CLOACINA-T-1483: the package sources of each tenant.
        "tenant_package_sources",
        // CLOACINA-T-1513: the state of the tenants file.
        "tenants_file_state",
        // CLOACINA-T-1372: the settings of each tenant.
        "tenant_settings",
        "trusted_keys",
        "ws_tickets",
    ];

    /// The bookkeeping of each schema (CLOACINA-T-1080): its applied
    /// migrations and its release row (CLOACINA-T-1087). They stay in each
    /// schema; only the admin user writes them, and no server role reaches
    /// them.
    pub const SERVER_BOOKKEEPING_TABLES: &[&str] =
        &["__diesel_schema_migrations", "cloacina_schema_release"];

    #[derive(diesel::QueryableByName)]
    struct SequenceName {
        #[diesel(sql_type = diesel::sql_types::Text)]
        name: String,
    }

    #[derive(diesel::QueryableByName)]
    struct ServerVersion {
        #[diesel(sql_type = diesel::sql_types::Integer)]
        version: i32,
    }

    /// Makes the server role of `schema_name` if it is absent (CLOACINA-T-1080).
    /// It gives the role the grants on each table of [`SERVER_ROLE_TABLES`]
    /// that exists. It makes the connected user a member that can `SET ROLE`
    /// to the role. You can run it again. It runs inside a transaction that
    /// holds the migration lock, so two servers never grant at the same time.
    ///
    /// The role is `NOLOGIN`: the server issues and stores no password. The
    /// server's pool connects as the admin user and runs `SET ROLE` at each checkout.
    /// The membership needs the admin option on the role: Postgres 16 gives
    /// it to the user that makes the role (with `CREATEROLE`).
    ///
    /// Then [`clear_other_names_in`] runs for the server role.
    fn ensure_server_role_in(
        conn: &mut diesel::PgConnection,
        schema_name: &str,
    ) -> Result<(), AdminError> {
        let database = current_database(conn)?;
        let role = server_role_name(schema_name, &database);
        let sql_error = |what: &str, e: diesel::result::Error| AdminError::SqlExecution {
            message: format!("{what} (role '{role}'): {e}"),
        };
        let existing = diesel::sql_query("SELECT COUNT(*) AS n FROM pg_roles WHERE rolname = $1")
            .bind::<diesel::sql_types::Text, _>(&role)
            .get_result::<RoleCount>(conn)
            .map_err(|e| sql_error("Failed to check for the server role", e))?;
        if existing.n == 0 {
            let sql = format!("CREATE ROLE \"{}\" NOLOGIN NOINHERIT", role);
            diesel::sql_query(&sql)
                .execute(conn)
                .map_err(|e| sql_error("Failed to create the server role", e))?;
            tracing::info!(tenant = %schema_name, %role, "server role made");
        }

        let mut grants = vec![format!(
            "GRANT USAGE ON SCHEMA {} TO \"{}\"",
            schema_name, role
        )];
        let mut present_tables = Vec::new();
        for table in SERVER_ROLE_TABLES {
            let qualified = format!("{}.{}", schema_name, table);
            let present = diesel::sql_query("SELECT to_regclass($1) IS NOT NULL AS present")
                .bind::<diesel::sql_types::Text, _>(&qualified)
                .get_result::<TablePresent>(conn)
                .map_err(|e| sql_error(&format!("Failed to look up table '{qualified}'"), e))?
                .present;
            if present {
                grants.push(format!(
                    "GRANT {} ON {} TO \"{}\"",
                    SERVER_ROLE_VERBS, qualified, role
                ));
                present_tables.push(table.to_string());
            }
        }
        // The sequences of those tables (a serial or identity column).
        let sequences = diesel::sql_query(
            "SELECT s.relname::text AS name \
             FROM pg_catalog.pg_class s \
             JOIN pg_catalog.pg_depend d ON d.objid = s.oid \
              AND d.classid = 'pg_catalog.pg_class'::regclass \
              AND d.refclassid = 'pg_catalog.pg_class'::regclass \
             JOIN pg_catalog.pg_class t ON t.oid = d.refobjid \
             JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace \
             WHERE s.relkind = 'S' AND n.nspname = $1 AND t.relname = ANY($2) \
             ORDER BY 1",
        )
        .bind::<diesel::sql_types::Text, _>(schema_name)
        .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(&present_tables)
        .load::<SequenceName>(conn)
        .map_err(|e| sql_error("Failed to list the sequences", e))?;
        for sequence in sequences {
            grants.push(format!(
                "GRANT USAGE ON SEQUENCE {}.\"{}\" TO \"{}\"",
                schema_name, sequence.name, role
            ));
        }

        // The connected user may `SET ROLE` to it. On Postgres 16 and later
        // it does not inherit the role's rights; before 16 a plain grant is
        // the only form (the role holds no right the user lacks).
        let version =
            diesel::sql_query("SELECT current_setting('server_version_num')::integer AS version")
                .get_result::<ServerVersion>(conn)
                .map_err(|e| sql_error("Failed to read the server version", e))?
                .version;
        grants.push(if version >= 160000 {
            format!(
                "GRANT \"{}\" TO CURRENT_USER WITH INHERIT FALSE, SET TRUE",
                role
            )
        } else {
            format!("GRANT \"{}\" TO CURRENT_USER", role)
        });

        for sql in grants {
            diesel::sql_query(&sql)
                .execute(conn)
                .map_err(|e| sql_error("Failed to grant", e))?;
        }
        clear_other_names_in(conn, TenantRole::Server, schema_name, &database)
    }

    /// What [`DatabaseAdmin::split_global_schema`] did.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum GlobalSplit {
        /// The tables of [`SERVER_GLOBAL_TABLES`] that moved from `public`,
        /// and the outbox rows that moved to `cloacina_global.delivery_outbox`.
        Moved {
            /// The names of the tables that moved, without a schema.
            tables: Vec<String>,
            /// The count of outbox rows that moved.
            outbox_rows: usize,
        },
        /// The mark is one minor ahead of this binary: nothing changed.
        PreviousMinor {
            /// The release that the mark names.
            written_by: String,
        },
    }

    #[derive(diesel::QueryableByName)]
    struct LayoutRow {
        #[diesel(sql_type = diesel::sql_types::Text)]
        written_by: String,
    }

    fn present(conn: &mut diesel::PgConnection, qualified: &str) -> Result<bool, AdminError> {
        diesel::sql_query("SELECT to_regclass($1) IS NOT NULL AS present")
            .bind::<diesel::sql_types::Text, _>(qualified)
            .get_result::<TablePresent>(conn)
            .map(|row| row.present)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to look up table '{qualified}': {e}"),
            })
    }

    #[derive(diesel::QueryableByName)]
    struct ColumnRow {
        #[diesel(sql_type = diesel::sql_types::Text)]
        column_name: String,
        #[diesel(sql_type = diesel::sql_types::Text)]
        column_type: String,
        #[diesel(sql_type = diesel::sql_types::Bool)]
        not_null: bool,
    }

    /// The columns of the table `qualified`: name, type and nullability, by
    /// name.
    fn table_columns(
        conn: &mut diesel::PgConnection,
        qualified: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, AdminError> {
        diesel::sql_query(
            "SELECT attname::text AS column_name, \
             format_type(atttypid, atttypmod) AS column_type, \
             attnotnull AS not_null \
             FROM pg_attribute \
             WHERE attrelid = to_regclass($1) AND attnum > 0 AND NOT attisdropped",
        )
        .bind::<diesel::sql_types::Text, _>(qualified)
        .get_results::<ColumnRow>(conn)
        .map(|rows| {
            rows.into_iter()
                .map(|row| {
                    let null = if row.not_null { "NOT NULL" } else { "NULL" };
                    (row.column_name, format!("{} {null}", row.column_type))
                })
                .collect()
        })
        .map_err(|e| AdminError::SqlExecution {
            message: format!("Failed to read the columns of {qualified}: {e}"),
        })
    }

    /// The columns where `public.delivery_outbox` and
    /// `cloacina_global.delivery_outbox` differ, one line each, or none when
    /// they agree (CLOACINA-T-1163). The function does not compare the
    /// defaults: each `id` takes its own sequence.
    fn outbox_column_differences(
        conn: &mut diesel::PgConnection,
    ) -> Result<Vec<String>, AdminError> {
        let public = table_columns(conn, "public.delivery_outbox")?;
        let global = table_columns(conn, &format!("{GLOBAL_SCHEMA}.delivery_outbox"))?;
        let mut differences = Vec::new();
        for (name, shape) in &public {
            match global.get(name) {
                None => differences.push(format!(
                    "'{name}' is in public.delivery_outbox only ({shape})"
                )),
                Some(other) if other != shape => differences.push(format!(
                    "'{name}' is {shape} in public.delivery_outbox and {other} in \
                     {GLOBAL_SCHEMA}.delivery_outbox"
                )),
                Some(_) => {}
            }
        }
        for (name, shape) in &global {
            if !public.contains_key(name) {
                differences.push(format!(
                    "'{name}' is in {GLOBAL_SCHEMA}.delivery_outbox only ({shape})"
                ));
            }
        }
        Ok(differences)
    }

    fn run_sql(conn: &mut diesel::PgConnection, sql: &str) -> Result<usize, AdminError> {
        diesel::sql_query(sql)
            .execute(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("{sql}: {e}"),
            })
    }

    /// The move of [`DatabaseAdmin::split_global_schema`], inside its
    /// transaction, as release `own`.
    pub(crate) fn split_global_schema_in(
        conn: &mut diesel::PgConnection,
        own: &str,
    ) -> Result<GlobalSplit, AdminError> {
        use crate::database::schema_release::{Verdict, check, release_of_row, release_row};
        take_migration_lock(conn)?;
        if present(conn, &format!("{GLOBAL_SCHEMA}.__diesel_schema_migrations"))? {
            return Err(AdminError::InvalidConfig {
                message: format!(
                    "a tenant schema is named '{GLOBAL_SCHEMA}'; that name is reserved for the \
                     server's global tables. Rename or remove that tenant, then start again"
                ),
            });
        }
        run_sql(
            conn,
            &format!("CREATE SCHEMA IF NOT EXISTS {GLOBAL_SCHEMA}"),
        )?;
        run_sql(
            conn,
            &format!(
                "CREATE TABLE IF NOT EXISTS {GLOBAL_SCHEMA}.{GLOBAL_LAYOUT_TABLE} (\
                 id INTEGER PRIMARY KEY CHECK (id = 1), \
                 written_by TEXT NOT NULL, \
                 moved_at TIMESTAMPTZ NOT NULL DEFAULT now())"
            ),
        )?;
        let written_by = diesel::sql_query(format!(
            "SELECT written_by FROM {GLOBAL_SCHEMA}.{GLOBAL_LAYOUT_TABLE} WHERE id = 1"
        ))
        .get_results::<LayoutRow>(conn)
        .map_err(|e| AdminError::SqlExecution {
            message: format!("Failed to read the global layout mark: {e}"),
        })?
        .first()
        .map(|row| release_of_row(&row.written_by).to_string());
        let write = match check(own, written_by.as_deref())
            .map_err(|message| AdminError::InvalidConfig { message })?
        {
            Verdict::PreviousMinor { written_by } => {
                return Ok(GlobalSplit::PreviousMinor { written_by });
            }
            Verdict::Migrate { write } => write,
        };

        let mut moved = Vec::new();
        for table in SERVER_GLOBAL_TABLES {
            let in_public = present(conn, &format!("public.{table}"))?;
            let in_global = present(conn, &format!("{GLOBAL_SCHEMA}.{table}"))?;
            match (in_public, in_global) {
                (true, false) => {
                    run_sql(
                        conn,
                        &format!("ALTER TABLE public.{table} SET SCHEMA {GLOBAL_SCHEMA}"),
                    )?;
                    moved.push(table.to_string());
                }
                (true, true) => {
                    return Err(AdminError::InvalidConfig {
                        message: format!(
                            "'{table}' is in both public and {GLOBAL_SCHEMA}; the server does \
                             not choose between them"
                        ),
                    });
                }
                _ => {}
            }
        }

        // The outbox: `public` keeps its own run-finished notices; every
        // other row is global.
        let mut outbox_rows = 0;
        if present(conn, "public.delivery_outbox")?
            && !present(conn, &format!("{GLOBAL_SCHEMA}.delivery_outbox"))?
        {
            let global = format!("{GLOBAL_SCHEMA}.delivery_outbox");
            for sql in [
                format!("CREATE TABLE {global} (LIKE public.delivery_outbox INCLUDING ALL)"),
                format!("CREATE SEQUENCE {global}_id_seq OWNED BY {global}.id"),
                format!(
                    "ALTER TABLE {global} ALTER COLUMN id SET DEFAULT \
                     nextval('{global}_id_seq'::regclass)"
                ),
                format!(
                    "SELECT setval('{global}_id_seq'::regclass, \
                     COALESCE((SELECT max(id) FROM public.delivery_outbox), 0) + 1, false)"
                ),
                format!(
                    "CREATE TRIGGER delivery_outbox_notify_trg AFTER INSERT ON {global} \
                     FOR EACH ROW EXECUTE FUNCTION public.delivery_outbox_notify()"
                ),
            ] {
                run_sql(conn, &sql)?;
            }
            outbox_rows = diesel::sql_query(format!(
                "INSERT INTO {global} SELECT * FROM public.delivery_outbox WHERE recipient <> $1"
            ))
            .bind::<diesel::sql_types::Text, _>(crate::run_alerts::RECIPIENT)
            .execute(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to move the global outbox rows: {e}"),
            })?;
            diesel::sql_query("DELETE FROM public.delivery_outbox WHERE recipient <> $1")
                .bind::<diesel::sql_types::Text, _>(crate::run_alerts::RECIPIENT)
                .execute(conn)
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Failed to move the global outbox rows: {e}"),
                })?;
        }

        // CLOACINA-T-1163: the migrations of `public` change
        // `public.delivery_outbox` only. A migration that changes it must
        // change `cloacina_global.delivery_outbox` too; a start where the two
        // differ stops here.
        if present(conn, "public.delivery_outbox")?
            && present(conn, &format!("{GLOBAL_SCHEMA}.delivery_outbox"))?
        {
            let differences = outbox_column_differences(conn)?;
            if !differences.is_empty() {
                return Err(AdminError::InvalidConfig {
                    message: format!(
                        "public.delivery_outbox and {GLOBAL_SCHEMA}.delivery_outbox differ: {}. \
                         A migration that changes delivery_outbox must change \
                         {GLOBAL_SCHEMA}.delivery_outbox too",
                        differences.join("; ")
                    ),
                });
            }
        }

        if write {
            diesel::sql_query(format!(
                "INSERT INTO {GLOBAL_SCHEMA}.{GLOBAL_LAYOUT_TABLE} (id, written_by, moved_at) \
                 VALUES (1, $1, now()) \
                 ON CONFLICT (id) DO UPDATE SET written_by = EXCLUDED.written_by, \
                 moved_at = EXCLUDED.moved_at"
            ))
            .bind::<diesel::sql_types::Text, _>(release_row(own))
            .execute(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to write the global layout mark: {e}"),
            })?;
        }
        Ok(GlobalSplit::Moved {
            tables: moved,
            outbox_rows,
        })
    }

    impl DatabaseAdmin {
        /// Moves the global tables out of `public` into [`GLOBAL_SCHEMA`]
        /// (CLOACINA-T-1080). The server runs it at start, after the
        /// migrations of `public`; embedded use and the daemon never do.
        ///
        /// All work runs in one transaction under the migration lock. You can
        /// run it again. The function takes the lock before the transaction
        /// starts (CLOACINA-T-1295). Thus servers that start together run the
        /// move one after the other, each on the catalog that the one before left.
        /// The steps:
        /// - A schema `cloacina_global` with migrations (a tenant of that
        ///   name) stops the move.
        /// - The release check of CLOACINA-T-1087 reads the mark
        ///   [`GLOBAL_LAYOUT_TABLE`]. It refuses a mark more than one minor
        ///   ahead. A mark one minor ahead changes nothing.
        /// - Each table of [`SERVER_GLOBAL_TABLES`] that is still in `public` moves.
        /// - The function makes `cloacina_global.delivery_outbox` once. Each
        ///   row of `public.delivery_outbox` that is not a run-finished notice
        ///   moves to it.
        /// - The function compares the columns of the two outboxes (name, type,
        ///   nullability). A difference stops the start (CLOACINA-T-1163).
        /// - The function sets the mark to this release.
        ///
        /// # Errors
        ///
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::InvalidConfig` when a tenant schema has the name `cloacina_global`.
        /// It also returns `AdminError::InvalidConfig` when the layout mark is more than one minor ahead.
        /// It also returns `AdminError::InvalidConfig` when a table is in both schemas, or when the two outboxes differ.
        /// Returns `AdminError::SqlExecution` when the migration lock, a statement or the transaction fails.
        pub async fn split_global_schema(&self) -> Result<GlobalSplit, AdminError> {
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;
            conn.interact(|conn| {
                // CLOACINA-T-1295: the lock is taken before the transaction
                // starts. A session that waits for it inside its transaction
                // keeps the catalog it had read before the wait, so it does
                // not see the schema another server made meanwhile, and
                // `CREATE SCHEMA IF NOT EXISTS` fails on a duplicate key. A
                // transaction that starts after the lock reads the catalog
                // afresh.
                take_session_migration_lock(conn)?;
                let split = conn.write_transaction::<GlobalSplit, AdminError, _>(|conn| {
                    split_global_schema_in(conn, crate::database::schema_release::RELEASE)
                });
                let released = release_session_migration_lock(conn);
                let split = split?;
                released?;
                Ok(split)
            })
            .await
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Transaction failed: {}", e),
            })?
        }

        /// Runs the pending migrations of `public` with the search path
        /// `public, cloacina_global` (CLOACINA-T-1080). The migration table
        /// and a new table go in `public`. A later migration that changes a
        /// global table finds it in `cloacina_global` after the server moves
        /// it. As for any schema, the migrations run under the migration lock
        /// and the release check. Returns how many ran.
        ///
        /// # Errors
        ///
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when a migration or the transaction fails.
        pub async fn migrate_public_schema(&self) -> Result<usize, AdminError> {
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;
            conn.interact(|conn| {
                conn.write_transaction::<usize, AdminError, _>(|conn: &mut diesel::PgConnection| {
                    run_sql(
                        conn,
                        &format!("SET LOCAL search_path TO public, {GLOBAL_SCHEMA}"),
                    )?;
                    crate::database::migration_lock::run_pending_postgres_migrations_locked(conn)
                        .map_err(|message| AdminError::SqlExecution { message })
                })
            })
            .await
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Transaction failed: {}", e),
            })?
        }
    }

    impl DatabaseAdmin {
        /// Makes the server role of `schema_name` if it is absent, gives it
        /// its grants and the connected user's membership, under the
        /// migration lock (CLOACINA-T-1080). A tenant schema gets it at
        /// tenant create and with each migration run. `public` gets it at
        /// each server start, after the global tables move to
        /// `cloacina_global` (`split_global_at_start` in cloacina-server).
        ///
        /// # Errors
        ///
        /// Returns `AdminError::InvalidSchema` when `schema_name` is not `public` and not a valid schema name.
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when the migration lock, a role statement or the transaction fails.
        pub async fn ensure_server_role(&self, schema_name: &str) -> Result<(), AdminError> {
            validate_build_schema(schema_name)?;
            let schema_name = schema_name.to_string();
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;
            conn.interact(move |conn| {
                conn.write_transaction::<(), AdminError, _>(|conn: &mut diesel::PgConnection| {
                    take_migration_lock(conn)?;
                    ensure_server_role_in(conn, &schema_name)
                })
            })
            .await
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Transaction failed: {}", e),
            })?
        }
    }

    impl DatabaseAdmin {
        /// Makes the build role of `schema_name` if it is absent and gives it
        /// its grants, under the migration lock (CLOACINA-T-1063). For
        /// `public` and for a tenant schema. The server runs it for `public`
        /// at start; a tenant schema gets it with each migration run.
        ///
        /// # Errors
        ///
        /// Returns `AdminError::InvalidSchema` when `schema_name` is not `public` and not a valid schema name.
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when the migration lock, a role statement or the transaction fails.
        pub async fn ensure_build_role(&self, schema_name: &str) -> Result<(), AdminError> {
            validate_build_schema(schema_name)?;
            let schema_name = schema_name.to_string();
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;
            conn.interact(move |conn| {
                conn.write_transaction::<(), AdminError, _>(|conn: &mut diesel::PgConnection| {
                    take_migration_lock(conn)?;
                    ensure_build_role_in(conn, &schema_name).map(|_| ())
                })
            })
            .await
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Transaction failed: {}", e),
            })?
        }

        /// Gives the build role of `schema_name` a new random password and
        /// returns it (CLOACINA-T-1063). When the role is absent, the function
        /// makes it first. The server keeps the password nowhere. The caller
        /// writes it only where the tenant's compiler reads it. The caller sets
        /// a new one at each start of that compiler.
        ///
        /// # Errors
        ///
        /// Returns `AdminError::InvalidSchema` when `schema_name` is not `public` and not a valid schema name.
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when the migration lock, a role statement, the password change or the transaction fails.
        pub async fn issue_build_password(
            &self,
            schema_name: &str,
        ) -> Result<BuildCredential, AdminError> {
            validate_build_schema(schema_name)?;
            let schema_name = schema_name.to_string();
            let password = generate_secure_password(32);
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;
            let escaped = escape_password(&password);
            let role = conn
                .interact(move |conn| {
                    conn.write_transaction::<String, AdminError, _>(
                        |conn: &mut diesel::PgConnection| {
                            take_migration_lock(conn)?;
                            let role = ensure_build_role_in(conn, &schema_name)?.name;
                            let sql =
                                format!("ALTER ROLE \"{role}\" WITH LOGIN PASSWORD '{escaped}'");
                            // The statement holds the password: its error text is
                            // not passed on.
                            diesel::sql_query(&sql).execute(conn).map_err(|_| {
                                AdminError::SqlExecution {
                                    message: format!(
                                        "Failed to set the password of role '{}'",
                                        role
                                    ),
                                }
                            })?;
                            Ok(role)
                        },
                    )
                })
                .await
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Transaction failed: {}", e),
                })??;
            Ok(BuildCredential { role, password })
        }
    }

    /// A role that is a member of a role of 0.15, see
    /// [`DatabaseAdmin::list_old_role_members`].
    #[derive(Debug, Clone, PartialEq, Eq, diesel::QueryableByName)]
    pub struct OldRoleMember {
        /// The role of 0.15: `<tenant>$build` or `<tenant>$server`.
        #[diesel(sql_type = diesel::sql_types::Text)]
        pub role: String,
        /// The member.
        #[diesel(sql_type = diesel::sql_types::Text)]
        pub member: String,
    }

    impl DatabaseAdmin {
        /// The members of the roles that 0.15 made for `schemas`, without the
        /// connected user (CLOACINA-A-0030, point 6). Somebody granted such a
        /// membership by hand, or a different deployment of the PostgreSQL
        /// server uses the role. The new roles do not get it. The server logs
        /// a warning for each one at its start.
        ///
        /// # Errors
        ///
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when the query fails.
        pub async fn list_old_role_members(
            &self,
            schemas: &[String],
        ) -> Result<Vec<OldRoleMember>, AdminError> {
            let roles: Vec<String> = schemas
                .iter()
                .flat_map(|schema| {
                    [
                        TenantRole::Build.old_name(schema),
                        TenantRole::Server.old_name(schema),
                    ]
                })
                .collect();
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;
            conn.interact(move |conn| {
                diesel::sql_query(
                    "SELECT DISTINCT r.rolname::text AS role, m.rolname::text AS member \
                     FROM pg_catalog.pg_auth_members a \
                     JOIN pg_catalog.pg_roles r ON r.oid = a.roleid \
                     JOIN pg_catalog.pg_roles m ON m.oid = a.member \
                     WHERE r.rolname::text = ANY($1) AND m.rolname <> current_user \
                     ORDER BY 1, 2",
                )
                .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(roles)
                .load::<OldRoleMember>(conn)
            })
            .await
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to list the members of the old roles: {e}"),
            })?
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to list the members of the old roles: {e}"),
            })
        }
    }

    /// Row of `list_migrated_tenant_schemas`.
    #[derive(diesel::QueryableByName)]
    struct SchemaName {
        #[diesel(sql_type = diesel::sql_types::Text)]
        nspname: String,
    }

    /// The longest wait for one lock in one try of
    /// [`DatabaseAdmin::remove_tenant`]. A different connection can hold a lock
    /// in the tenant's schema, for example a runner on another server.
    pub(crate) const REMOVE_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

    /// How many times [`DatabaseAdmin::remove_tenant`] runs its transaction,
    /// when a lock of a different connection stops it.
    const REMOVE_TRIES: u32 = 3;

    /// What [`DatabaseAdmin::remove_tenant`] deletes in the admin schema
    /// (CLOACINA-T-1095), in this order, then the rows of
    /// `TENANT_FLEET_ROWS`. Each entry is the table and the `WHERE` of the
    /// delete. `$1` is the tenant (the schema name). `$2` is the `org_id` of
    /// the tenant (`tenant_org_id`). The sessions go before the keys they name.
    ///
    /// These tables stay:
    /// - `audit_events`: the record.
    /// - `login_throttle`: counters that expire and grant nothing.
    /// - `execution_events` and `fleet_result_inbox`: their rows are in the
    ///   tenant schema or have no tenant column. The server removes them by age.
    pub(crate) const TENANT_ROWS: &[(&str, &str)] = &[
        (
            "oidc_sessions",
            "key_id IN (SELECT id FROM api_keys WHERE tenant_id = $1)",
        ),
        ("api_keys", "tenant_id = $1"),
        ("ws_tickets", "tenant_id = $1"),
        ("local_accounts", "tenant_id = $1"),
        ("delivery_outbox", "tenant_id = $1"),
        ("reactor_firings", "tenant_id = $1"),
        ("reactor_trigger_subscriptions", "tenant_id = $1"),
        ("reactor_owner_addresses", "tenant_id = $1"),
        ("reactor_assignments", "tenant_id = $1"),
        // CLOACINA-T-1379: the rows outside the tenant's schema (a server
        // with one schema). The rows of the schema go with the schema.
        ("reactor_checkpoints", "tenant_id = $1"),
        ("trusted_keys", "org_id = $2::uuid"),
        ("signing_keys", "org_id = $2::uuid"),
        ("package_signatures", "org_id = $2::uuid"),
        (
            "key_trust_acls",
            "parent_org_id = $2::uuid OR child_org_id = $2::uuid",
        ),
        ("secrets", "org_id = $2::uuid"),
        ("tenant_data_keys", "org_id = $2::uuid"),
        // CLOACINA-T-1372.
        ("tenant_settings", "tenant_id = $1"),
        // CLOACINA-T-1483.
        ("tenant_package_sources", "tenant_id = $1"),
    ];

    #[derive(diesel::QueryableByName)]
    struct Present {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        present: bool,
    }

    /// Whether the admin schema (the connection's search path) has `table`.
    fn has_table(conn: &mut diesel::PgConnection, table: &str) -> Result<bool, AdminError> {
        diesel::sql_query("SELECT to_regclass($1) IS NOT NULL AS present")
            .bind::<diesel::sql_types::Text, _>(table)
            .get_result::<Present>(conn)
            .map(|r| r.present)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to look up table '{}': {}", table, e),
            })
    }

    /// The rows that make the fleet loop run agents for a tenant: its limit,
    /// its desired count, its pools and its agents. Tenant removal deletes
    /// them before it drops the schema (`remove_tenant_fleet_rows`), so a
    /// removal that stops later leaves nothing for the loop to start again.
    /// The tenant's declarations of the tenants file (CLOACINA-T-1513) go
    /// with them: the file declares no removed tenant.
    pub(crate) const TENANT_FLEET_ROWS: &[(&str, &str)] = &[
        ("agent_capacity_limits", "tenant_id = $1"),
        ("agent_desired_counts", "tenant_id = $1"),
        ("agent_pool_scale", "tenant_id = $1"),
        ("agent_pools", "tenant_id = $1"),
        // CLOACINA-T-1172: the agents' keys, before the agents they name.
        (
            "fleet_agent_keys",
            "agent_id IN (SELECT agent_id FROM fleet_agents WHERE tenant_id = $1)",
        ),
        ("fleet_agents", "tenant_id = $1"),
        // CLOACINA-T-1513: what the tenants file declares of the tenant.
        ("tenant_declarations", "tenant_id = $1"),
    ];

    impl DatabaseAdmin {
        /// Delete the tenant's rows of `TENANT_FLEET_ROWS` in one
        /// transaction (CLOACINA-T-1095). Safe to run again. The server calls
        /// it during tenant removal, after the actuator has removed the
        /// tenant's agents and before [`DatabaseAdmin::remove_tenant`].
        ///
        /// # Errors
        ///
        /// Returns `AdminError::InvalidSchema` when `schema_name` is not a valid schema name.
        /// Returns `AdminError::Pool` when it cannot get a database connection.
        /// Returns `AdminError::SqlExecution` when a delete or the transaction fails.
        pub async fn remove_tenant_fleet_rows(&self, schema_name: &str) -> Result<(), AdminError> {
            validate_schema_name(schema_name)?;
            let conn = self
                .database
                .get_postgres_connection()
                .await
                .map_err(|e| AdminError::Pool(e.to_string()))?;
            let tenant = schema_name.to_string();
            conn.interact(move |conn| {
                conn.write_transaction::<(), AdminError, _>(|conn: &mut diesel::PgConnection| {
                    delete_rows(conn, &tenant, "", TENANT_FLEET_ROWS)
                })
            })
            .await
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Transaction failed: {}", e),
            })?
        }
    }

    /// Deletes the rows of `rows` (table, filter) for `tenant` and `org`.
    /// The function skips a table that the admin schema does not have.
    fn delete_rows(
        conn: &mut diesel::PgConnection,
        tenant: &str,
        org: &str,
        rows: &[(&str, &str)],
    ) -> Result<(), AdminError> {
        for (table, filter) in rows {
            if !has_table(conn, table)? {
                continue;
            }
            let sql = format!("DELETE FROM {} WHERE {}", table, filter);
            diesel::sql_query(&sql)
                .bind::<diesel::sql_types::Text, _>(tenant)
                .bind::<diesel::sql_types::Text, _>(org)
                .execute(conn)
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Failed to delete the tenant's rows of '{}': {}", table, e),
                })?;
        }
        Ok(())
    }

    /// Delete the tenant's rows of `TENANT_ROWS` and, while its schema
    /// exists, add the `tenant.removed` audit row. Runs inside the
    /// transaction of `remove_tenant`. Safe to run again: a second run finds
    /// nothing to delete and, with the schema gone, adds no audit row.
    fn remove_tenant_rows(
        conn: &mut diesel::PgConnection,
        tenant: &str,
        org_id: uuid::Uuid,
    ) -> Result<(), AdminError> {
        delete_rows(conn, tenant, &org_id.to_string(), TENANT_ROWS)?;
        delete_rows(conn, tenant, "", TENANT_FLEET_ROWS)?;
        if has_table(conn, "audit_events")? {
            diesel::sql_query(
                "INSERT INTO audit_events \
                 (created_at, tenant_id, actor_key_id, actor_key_name, action, target_kind, \
                  target, outcome, detail) \
                 SELECT now() AT TIME ZONE 'UTC', $1, 'system', 'tenant-removal', $2, 'tenant', \
                        $1, 'ok', '{}' \
                 WHERE EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)",
            )
            .bind::<diesel::sql_types::Text, _>(tenant)
            .bind::<diesel::sql_types::Text, _>(
                crate::dal::unified::audit_events::ACTION_TENANT_REMOVED,
            )
            .execute(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to write the tenant.removed audit row: {}", e),
            })?;
        }
        Ok(())
    }

    /// The statements of [`DatabaseAdmin::remove_tenant`], in its transaction.
    fn remove_tenant_in_transaction(
        conn: &mut diesel::PgConnection,
        schema_name: &str,
        username: &str,
        org_id: uuid::Uuid,
    ) -> Result<(), AdminError> {
        let sql = format!(
            "SET LOCAL lock_timeout = '{}ms'",
            REMOVE_LOCK_TIMEOUT.as_millis()
        );
        diesel::sql_query(&sql)
            .execute(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to set the lock timeout: {}", e),
            })?;

        // 0. The tenant's rows in the admin schema
        // (CLOACINA-T-1095), and the audit boundary.
        remove_tenant_rows(conn, schema_name, org_id)?;

        // 1. Drop schema (with CASCADE to remove all objects).
        // The schema goes first: its grants and the default
        // privileges that `create_tenant` gave the user go
        // with it. While they are there, Postgres refuses to
        // drop the user.
        let sql = format!("DROP SCHEMA IF EXISTS {} CASCADE", schema_name);
        diesel::sql_query(&sql)
            .execute(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to drop schema '{}': {}", schema_name, e),
            })?;

        // 2. Drop user
        let sql = format!("DROP USER IF EXISTS {}", username);
        diesel::sql_query(&sql)
            .execute(conn)
            .map_err(|e| AdminError::SqlExecution {
                message: format!("Failed to drop user '{}': {}", username, e),
            })?;

        // 3. Drop the build role (CLOACINA-T-1063) and the
        // server role (CLOACINA-T-1080). Their grants went
        // with the schema.
        let database = current_database(conn)?;
        for role in [
            build_role_name(schema_name, &database),
            server_role_name(schema_name, &database),
        ] {
            let sql = format!("DROP ROLE IF EXISTS \"{}\"", role);
            diesel::sql_query(&sql)
                .execute(conn)
                .map_err(|e| AdminError::SqlExecution {
                    message: format!("Failed to drop role '{}': {}", role, e),
                })?;
        }

        // 4. The roles that 0.15 made for the tenant.
        drop_old_roles_in(conn, schema_name);

        Ok(())
    }

    /// True for the error of a statement that waited too long for a lock, or
    /// that PostgreSQL ended because of a deadlock. The transaction can run
    /// again. Diesel gives the two only as text.
    fn lost_a_lock(error: &AdminError) -> bool {
        let text = error.to_string();
        text.contains("canceling statement due to lock timeout")
            || text.contains("deadlock detected")
    }

    fn generate_secure_password(length: usize) -> String {
        // Use only alphanumeric characters to avoid URL/connection string issues
        let charset: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ\
                              abcdefghijklmnopqrstuvwxyz\
                              0123456789";
        let mut rng = rand::rng();
        (0..length)
            .map(|_| {
                let idx = rng.random_range(0..charset.len());
                charset[idx] as char
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn test_generate_secure_password() {
            let password = generate_secure_password(32);
            assert_eq!(password.len(), 32);

            // Verify it contains mixed characters
            let has_upper = password.chars().any(|c| c.is_ascii_uppercase());
            let has_lower = password.chars().any(|c| c.is_ascii_lowercase());
            let has_digit = password.chars().any(|c| c.is_ascii_digit());

            assert!(has_upper || has_lower || has_digit);
        }

        /// CLOACINA-T-1035: a `CREATE USER` that fails because the role is
        /// there is "tenant exists", with no SQL text in the message.
        #[test]
        fn create_user_error_maps_an_existing_role_to_tenant_exists() {
            let e = create_user_error("team_a", "role \"team_a\" already exists");
            assert!(matches!(&e, AdminError::TenantExists { name } if name == "team_a"));
            assert_eq!(e.to_string(), "tenant 'team_a' already exists");
        }

        #[test]
        fn create_user_error_keeps_other_failures_as_sql_errors() {
            let e = create_user_error("team_a", "permission denied to create role");
            assert!(matches!(e, AdminError::SqlExecution { .. }));
        }

        /// CLOACINA-T-1063, CLOACINA-T-1714: a build role name holds the
        /// database, never is the name of a tenant role, and fits in the 63
        /// bytes of PostgreSQL.
        #[test]
        fn a_role_name_holds_the_database() {
            for (name, expected) in [
                (build_role_name("acme", "staging"), "acme$build$staging"),
                (build_role_name("Acme", "staging"), "acme$build$staging"),
                (build_role_name("public", "my-db_2"), "public$build$my-db_2"),
                (server_role_name("acme", "staging"), "acme$server$staging"),
            ] {
                assert_eq!(name, expected);
                assert!(validate_username(&name).is_err(), "{name}");
                crate::database::connection::validate_role_name(&name).expect("a role name");
            }
        }

        /// CLOACINA-T-1714: a tenant name of 63 bytes, a database name of 63
        /// bytes, and a database name with upper case and a space.
        #[test]
        fn a_role_name_that_does_not_fit_has_a_hash() {
            let long = "a".repeat(63);
            for (tenant, database) in [
                (long.as_str(), "staging"),
                ("acme", long.as_str()),
                (long.as_str(), long.as_str()),
                ("acme", "My DB"),
                ("acme", "donn\u{e9}es"),
                ("acme", "a$b"),
                ("acme", "a\"b"),
            ] {
                for (kind, keep) in [(TenantRole::Build, 40), (TenantRole::Server, 39)] {
                    let role = kind.name(tenant, database);
                    let start = format!("{}${}$", &tenant[..tenant.len().min(keep)], kind.suffix());
                    let hash = role
                        .strip_prefix(&start)
                        .unwrap_or_else(|| panic!("{role}"));
                    assert_eq!(hash.len(), 16, "{role}");
                    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()), "{role}");
                    assert!(role.len() <= MAX_ROLE_NAME, "{role}");
                    crate::database::connection::validate_role_name(&role).expect("a role name");
                    // The hash holds the two names, and is not the old name.
                    assert_ne!(role, kind.name(tenant, "other db"));
                    assert_ne!(role, kind.old_name(tenant));
                }
            }
            assert_ne!(
                build_role_name(&format!("{}a", "x".repeat(60)), "staging"),
                build_role_name(&format!("{}b", "x".repeat(60)), "staging"),
                "two long names with one start differ"
            );
            // 63 bytes fit in the plain form, 64 do not.
            let fits = "d".repeat(63 - "acme$build$".len());
            assert_eq!(build_role_name("acme", &fits), format!("acme$build${fits}"));
            assert!(!build_role_name("acme", &format!("{fits}d")).contains(&fits));
        }

        /// The names that a server of 0.15 uses. The two hashes are from the
        /// release: the SHA-256 of 63 times `a`.
        #[test]
        fn the_old_names_are_those_of_the_release_before() {
            assert_eq!(TenantRole::Build.old_name("Acme"), "acme$build");
            assert_eq!(TenantRole::Server.old_name("acme"), "acme$server");
            let fits = "y".repeat(57);
            assert_eq!(TenantRole::Build.old_name(&fits), format!("{fits}$build"));
            let long = "a".repeat(63);
            assert_eq!(
                TenantRole::Build.old_name(&long),
                format!("{}$build$7d3e74a05d7db15b", "a".repeat(40))
            );
            assert_eq!(
                TenantRole::Server.old_name(&long),
                format!("{}$server$7d3e74a05d7db15b", "a".repeat(39))
            );
        }

        #[test]
        fn a_session_role_name_is_checked() {
            use crate::database::connection::validate_role_name;
            for bad in [
                "",
                "Acme$server",
                "a\"b",
                "a b",
                "1abc",
                "a;b",
                &"a".repeat(64),
            ] {
                assert!(validate_role_name(bad).is_err(), "{bad:?}");
            }
        }

        #[test]
        fn a_build_credential_prints_no_password() {
            let c = BuildCredential {
                role: "acme$build$staging".into(),
                password: "not-for-logs".into(),
            };
            assert!(!format!("{c:?}").contains("not-for-logs"));
        }

        #[test]
        fn test_username_validation_rejects_sql_injection() {
            // Verify that SQL injection attempts in usernames are rejected
            assert!(matches!(
                validate_username("admin'; DROP TABLE users; --"),
                Err(UsernameError::InvalidCharacters(_))
            ));

            assert!(matches!(
                validate_username("user' OR '1'='1"),
                Err(UsernameError::InvalidCharacters(_))
            ));

            // Spaces are not allowed
            assert!(matches!(
                validate_username("admin user"),
                Err(UsernameError::InvalidCharacters(_))
            ));

            // Valid username should pass
            assert!(validate_username("valid_user_123").is_ok());
        }

        #[test]
        fn test_schema_validation_rejects_sql_injection() {
            // Verify that SQL injection attempts in schema names are rejected
            assert!(matches!(
                validate_schema_name("tenant; DROP SCHEMA public; --"),
                Err(SchemaError::InvalidCharacters(_))
            ));

            assert!(matches!(
                validate_schema_name("schema' OR '1'='1"),
                Err(SchemaError::InvalidCharacters(_))
            ));

            // Valid schema should pass
            assert!(validate_schema_name("valid_schema_123").is_ok());
        }

        #[test]
        fn test_reserved_usernames_rejected() {
            // PostgreSQL superuser
            assert!(matches!(
                validate_username("postgres"),
                Err(UsernameError::ReservedName(_))
            ));

            // System roles
            assert!(matches!(
                validate_username("pg_read_all_data"),
                Err(UsernameError::ReservedName(_))
            ));
        }
    }
}
