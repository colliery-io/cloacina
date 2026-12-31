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

//! Database connection management for PostgreSQL and SQLite.
//!
//! This module gives an async connection pool that uses `deadpool-diesel`.
//! It manages the pool and the life of each connection. Many threads can
//! use the pool at the same time.
//!
//! # Features
//!
//! - A connection pool with a size that you set (PostgreSQL)
//! - Connection management that is safe across threads
//! - Automatic connection cleanup
//! - A URL configures PostgreSQL
//! - A file path or `:memory:` configures SQLite
//!
//! # Example
//!
//! ```rust,ignore
//! use cloacina::database::connection::Database;
//!
//! // PostgreSQL
//! let db = Database::new(
//!     "postgres://username:password@localhost:5432",
//!     "my_database",
//!     10
//! );
//!
//! // SQLite
//! let db = Database::new(
//!     "path/to/database.db",
//!     "", // Not used for SQLite
//!     10
//! );
//! ```

mod backend;
mod schema_validation;

// Re-export all public types
pub use backend::{AnyConnection, AnyPool, BackendType, WriteTransaction};
pub use schema_validation::{
    SchemaError, UsernameError, escape_password, validate_schema_name, validate_username,
};

// Legacy type aliases - conditional on features
#[cfg(feature = "postgres")]
pub use backend::{DbConnection, DbConnectionManager, DbPool};

#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
pub use backend::{DbConnection, DbPool};

#[cfg(feature = "sqlite")]
use std::sync::Arc;
#[cfg(feature = "sqlite")]
use tempfile::TempDir;
use thiserror::Error;
use tracing::{info, warn};
use url::Url;

#[cfg(feature = "postgres")]
use deadpool_diesel::postgres::{Manager as PgManager, Pool as PgPool, Runtime as PgRuntime};
#[cfg(feature = "sqlite")]
use deadpool_diesel::sqlite::{
    Manager as SqliteManager, Pool as SqlitePool, Runtime as SqliteRuntime,
};

/// The size of the SQLite connection pool. The SQLite-only build and the
/// build with both backends use the same size.
///
/// The size must be more than 1. The engine holds many SQLite connections at
/// the same time: the scheduler loop, the executor and the heartbeat. With a
/// pool of 1, the executor locks or times out.
///
/// CLOACINA-T-0741 tried a pool of 1 against the `database is locked` and
/// WAL-lock flake. That change **broke 27 executor integration tests each
/// time**. Thus one connection at a time is not an option. The size stays 4
/// (CLOACINA-T-0622). A different fix must stop the flake: WAL or checkpoint
/// tuning, a shorter hold on each connection, or a retry on timeout. See
/// [[CLOACINA-T-0741]].
#[cfg(feature = "sqlite")]
const SQLITE_POOL_SIZE: usize = 4;

/// The longest wait for a pool connection. Without a limit, a full or busy
/// pool waits *with no end* for a connection. The small SQLite pool is the
/// most likely case. A checkout then stops until an outer timeout kills the
/// process: the 180 s scenario kill of the SQLite flake. With the limit, the
/// same problem gives a fast `pool timeout` error to the caller of the
/// checkout.
///
/// The same limit holds for a new connection and for the check of a pooled
/// connection (CLOACINA-T-1701). A lost network packet or a query that still
/// runs on the connection would stop the checkout for minutes, or with no end.
const POOL_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The errors of database operations.
///
/// This error type covers failures of the pool creation, the URL parse,
/// the migrations and the schema validation.
#[derive(Debug, Error)]
pub enum DatabaseError {
    /// The connection pool could not start.
    #[error("Failed to create {backend} connection pool: {source}")]
    PoolCreation {
        /// The name of the backend: `PostgreSQL` or `SQLite`.
        backend: &'static str,
        /// The cause of the failure.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// The database URL did not parse.
    #[error("Invalid database URL: {0}")]
    InvalidUrl(#[from] url::ParseError),

    /// The schema name is not valid.
    #[error("Schema validation failed: {0}")]
    Schema(#[from] SchemaError),

    /// A migration failed.
    #[error("Migration failed: {0}")]
    Migration(String),

    /// A session role name that is not a plain role name (CLOACINA-T-1080).
    #[error(
        "Invalid session role '{0}': 1-63 characters, lower-case letters, digits, '_', '-' and '$'"
    )]
    InvalidRole(String),

    /// A database URL of no backend of this build (CLOACINA-T-1206).
    #[error("Unknown database URL: the scheme is {scheme}; expected {expected}")]
    UnknownBackend {
        /// The scheme of the URL, or `(none)`. Not the URL: it can hold a
        /// password.
        scheme: String,
        /// The URLs that this build accepts.
        expected: &'static str,
    },
}

/// Checks a session role name (CLOACINA-T-1080): 1 to 63 bytes of lower-case
/// ASCII letters, digits, `_`, `-` and `$`, starting with a letter or `_`. The
/// name goes into `SET ROLE "<name>"`.
pub(crate) fn validate_role_name(role: &str) -> Result<&str, DatabaseError> {
    let starts_well = role
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_');
    let chars_ok = role
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '$'));
    if role.len() <= 63 && starts_well && chars_ok {
        Ok(role)
    } else {
        Err(DatabaseError::InvalidRole(role.to_string()))
    }
}

/// The `application_name` of a connection that took `role` with `SET ROLE`
/// (CLOACINA-T-1170): the role name. Thus a check outside the server sees
/// in `pg_stat_activity` which role each connection of a tenant pool uses.
/// The pool sets it in the same batch as `SET ROLE`. When `SET ROLE` fails,
/// the name does not stay. The client sets the name, so it is not proof of the role.
#[cfg(any(test, feature = "postgres"))]
pub(crate) fn session_role_application_name(role: &str) -> String {
    role.to_string()
}

/// The `application_name` of a connection that failed to take `role`
/// (CLOACINA-T-1170): `failed:<role>`, cut to the 63 bytes Postgres keeps.
pub fn failed_role_application_name(role: &str) -> String {
    let mut name = format!("failed:{role}");
    // Role names are ASCII (`validate_role_name`): any byte is a boundary.
    name.truncate(63);
    name
}

/// Gives a connection that failed to take `role` the `application_name`
/// [`failed_role_application_name`]. Thus the failure shows in
/// `pg_stat_activity` (CLOACINA-T-1170). When this fails, the function logs
/// a warning and goes on.
#[cfg(feature = "postgres")]
async fn mark_role_failed(conn: &deadpool::managed::Object<PgManager>, role: &str) {
    use diesel::connection::SimpleConnection;
    let sql = format!(
        "SET application_name TO '{}'",
        failed_role_application_name(role)
    );
    let outcome = conn.interact(move |conn| conn.batch_execute(&sql)).await;
    let failed = match outcome {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(e) => Some(e.to_string()),
    };
    if let Some(error) = failed {
        tracing::warn!(%role, %error, "could not mark the connection's failed session role (CLOACINA-T-1170)");
    }
}

/// The strict search path flag of the process. CLOACINA-T-0582.
///
/// When `true`, `Database::get_connection_with_schema` runs a second check
/// after the `SET search_path`. The check reads `current_schema()` and
/// `current_user`. Thus it catches a `SET` that succeeded but gave the wrong
/// schema or the wrong session role.
///
/// The flag is `true` in each process (CLOACINA-T-1686). PostgreSQL takes a
/// `search_path` whose first schema does not exist, or that the role cannot
/// use, and finds each table in `public`. Without the second check, a pool
/// of such a schema reads and writes the tables of `public`. The check costs
/// one round trip at each checkout of a pool with a tenant schema. A failed
/// `SET` always returns an error, with or without this flag.
static STRICT_SEARCH_PATH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Sets the strict search path flag of the process. CLOACINA-T-0582.
/// A second call with the same value changes nothing. You can call it at
/// any point of the process start.
///
/// The flag is on by default. `false` turns the second check off: then a
/// pool whose tenant schema does not exist works in `public`.
pub fn set_strict_search_path(enabled: bool) {
    STRICT_SEARCH_PATH.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Reads the strict search path flag of the process. CLOACINA-T-0582.
#[cfg(any(test, feature = "postgres"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn is_strict_search_path() -> bool {
    STRICT_SEARCH_PATH.load(std::sync::atomic::Ordering::Relaxed)
}

/// The row of the strict check `SELECT current_schema()`.
/// `current_schema()` returns NULL when the path names no schema. The row
/// holds that as `Option<String>`. CLOACINA-T-0582.
#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName, Debug)]
struct CurrentSchemaRow {
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
    s: Option<String>,
    /// `current_user`: the session role when the pool has one
    /// (CLOACINA-T-1080).
    #[diesel(sql_type = diesel::sql_types::Text)]
    u: String,
}

/// The row of [`Database::tenant_schema_exists`].
#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName, Debug)]
struct SchemaPresentRow {
    #[diesel(sql_type = diesel::sql_types::Bool)]
    present: bool,
}

/// A PostgreSQL connection of the pool.
#[cfg(feature = "postgres")]
type PgConnectionObject = deadpool::managed::Object<PgManager>;

/// The error of a PostgreSQL checkout.
#[cfg(feature = "postgres")]
type PgPoolError = deadpool::managed::PoolError<deadpool_diesel::Error>;

/// Reads `current_schema()` and `current_user` of the connection
/// (CLOACINA-T-0582, CLOACINA-T-1080).
#[cfg(feature = "postgres")]
async fn probe_current_schema(
    conn: &PgConnectionObject,
) -> Result<Result<CurrentSchemaRow, diesel::result::Error>, deadpool_diesel::InteractError> {
    use diesel::prelude::*;
    conn.interact(|conn| {
        diesel::sql_query("SELECT current_schema() AS s, current_user::text AS u").get_result(conn)
    })
    .await
}

/// The strict check of a pool with a search path head (CLOACINA-T-1080):
/// `current_user` must be `expected`. When it is not, or the probe fails,
/// the function marks the role as failed and returns an error.
#[cfg(feature = "postgres")]
async fn check_head_session_role(
    conn: &PgConnectionObject,
    head: &str,
    expected: String,
) -> Result<(), PgPoolError> {
    let actual = match probe_current_schema(conn).await {
        Ok(Ok(row)) => row.u,
        Ok(Err(e)) => format!("<probe failed: {e}>"),
        Err(e) => format!("<probe failed: {e}>"),
    };
    if actual != expected {
        mark_role_failed(conn, &expected).await;
        return Err(search_path_pool_error(
            head,
            &format!("session role mismatch: expected '{expected}', got '{actual}'"),
        ));
    }
    Ok(())
}

/// The schema name as PostgreSQL holds it. The pool writes the name in SQL
/// with no quotes, and PostgreSQL folds such a name to lower case. A valid
/// schema name is ASCII.
#[cfg(feature = "postgres")]
fn folded_schema_name(schema: &str) -> String {
    schema.to_ascii_lowercase()
}

/// True when the database holds the schema. A role needs no right on the
/// schema or on the database to ask.
#[cfg(feature = "postgres")]
pub(super) fn schema_exists(
    conn: &mut diesel::PgConnection,
    schema: &str,
) -> diesel::QueryResult<bool> {
    use diesel::prelude::*;

    diesel::sql_query(
        "SELECT EXISTS(SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = $1) AS present",
    )
    .bind::<diesel::sql_types::Text, _>(folded_schema_name(schema))
    .get_result::<SchemaPresentRow>(conn)
    .map(|row| row.present)
}

/// The cause text of a search path whose first usable schema is not the
/// tenant schema (CLOACINA-T-1686). `actual` is `current_schema()`.
#[cfg(feature = "postgres")]
fn schema_not_first_cause(expected_schema: &str, actual: Option<&str>) -> String {
    format!(
        "the schema '{expected_schema}' does not exist, or this role cannot use it. No query \
         runs: it would read and write the tables of a different schema. \
         search_path mismatch: expected '{expected_schema}', got {actual:?}"
    )
}

/// The strict check of a pool with a tenant schema (CLOACINA-T-0582).
/// `current_schema()` must be `expected_schema`. It is the first schema in
/// the path that exists and that the role can use. `current_user` must be
/// `expected_role` when the pool has one. Each failure logs and returns an
/// error.
#[cfg(feature = "postgres")]
// Cognitive complexity 35 (limit 25), 7 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn check_tenant_search_path(
    conn: &PgConnectionObject,
    expected_schema: String,
    expected_role: Option<String>,
) -> Result<(), PgPoolError> {
    let folded = folded_schema_name(&expected_schema);
    match probe_current_schema(conn).await {
        Ok(Ok(row))
            if row.s.as_deref() == Some(folded.as_str())
                && expected_role.as_ref().is_none_or(|r| *r == row.u) =>
        {
            // Match — connection is good.
            Ok(())
        }
        Ok(Ok(row)) if row.s.as_deref() == Some(folded.as_str()) => {
            // CLOACINA-T-1080: the schema is right, the role is not.
            tracing::error!(
                tenant_schema = %expected_schema,
                expected_role = ?expected_role,
                actual = %row.u,
                "current_user mismatch — connection is not the tenant's session role (CLOACINA-T-1080)"
            );
            if let Some(ref role) = expected_role {
                mark_role_failed(conn, role).await;
            }
            Err(search_path_pool_error(
                &expected_schema,
                &format!(
                    "session role mismatch: expected {:?}, got '{}'",
                    expected_role, row.u
                ),
            ))
        }
        Ok(Ok(row)) => {
            tracing::error!(
                tenant_schema = %expected_schema,
                actual = ?row.s,
                "current_schema() mismatch — connection search_path is not the expected tenant schema (CLOACI-T-0582)"
            );
            Err(search_path_pool_error(
                &expected_schema,
                &schema_not_first_cause(&expected_schema, row.s.as_deref()),
            ))
        }
        Ok(Err(diesel_err)) => {
            tracing::error!(
                tenant_schema = %expected_schema,
                error = %diesel_err,
                "current_schema() probe failed; rejecting connection (CLOACI-T-0582)"
            );
            Err(search_path_pool_error(
                &expected_schema,
                &format!("{}", diesel_err),
            ))
        }
        Err(interact_err) => {
            tracing::error!(
                tenant_schema = %expected_schema,
                error = %interact_err,
                "current_schema() interact failed; rejecting connection (CLOACI-T-0582)"
            );
            Err(search_path_pool_error(
                &expected_schema,
                &format!("{}", interact_err),
            ))
        }
    }
}

/// Makes a `PoolError::Backend` that holds a search_path failure
/// (CLOACINA-T-0582). Thus the caller gets a typed error, not a silent
/// fallback. The error message names the tenant schema and the cause.
#[cfg(feature = "postgres")]
fn search_path_pool_error(
    tenant_schema: &str,
    cause: &str,
) -> deadpool::managed::PoolError<deadpool_diesel::Error> {
    // Encode as `Ping(QueryBuilderError)` so the public PoolError surface
    // stays unchanged while still surfacing our message. `QueryBuilderError`
    // takes `Box<dyn Error + Send + Sync>` which gives us free-form text.
    let inner = diesel::result::Error::QueryBuilderError(
        format!(
            "search_path setup failed for tenant '{}': {} (CLOACI-T-0582)",
            tenant_schema, cause
        )
        .into(),
    );
    deadpool::managed::PoolError::Backend(deadpool_diesel::Error::Ping(inner))
}

/// The error of a connection method called on a database of the other
/// backend (CLOACINA-T-1475): `method` needs `wanted`, and the database is
/// `actual`. Encoded as `search_path_pool_error` is, so the return type of the
/// connection methods stays the same.
#[cfg(all(feature = "postgres", feature = "sqlite"))]
fn wrong_backend_pool_error(
    method: &str,
    wanted: &str,
    actual: &str,
) -> deadpool::managed::PoolError<deadpool_diesel::Error> {
    let inner = diesel::result::Error::QueryBuilderError(
        format!("{method} needs a {wanted} database, and this database is {actual}").into(),
    );
    deadpool::managed::PoolError::Backend(deadpool_diesel::Error::Ping(inner))
}

/// A pool of database connections.
///
/// This struct wraps a connection pool. Many parts of the application can
/// share its connections, also across threads. It selects PostgreSQL or
/// SQLite at runtime.
///
/// # Thread Safety
///
/// The `Database` struct is `Clone`, and threads can share it safely.
/// Each clone uses the same connection pool.
#[derive(Clone)]
pub struct Database {
    /// The connection pool (PostgreSQL or SQLite).
    pool: AnyPool,
    /// The detected backend type.
    backend: BackendType,
    /// The PostgreSQL schema name that isolates a tenant. SQLite ignores it.
    schema: Option<String>,
    /// The role each PostgreSQL checkout takes with `SET ROLE`
    /// (CLOACINA-T-1080). `None`: the connected user, as before. Only a pool
    /// that sets a `search_path` takes it.
    role: Option<String>,
    /// For a pool with no tenant schema: the schema its `search_path` names
    /// first (CLOACINA-T-1080). `cloacina_global` for the server's admin
    /// pool (`cloacina_global, public`), `public` for the server's pool of
    /// `public`. `None`: no `SET`, as before.
    path_head: Option<String>,
    /// The PostgreSQL endpoint that this pool connects to, without ANY user
    /// part: `postgresql://host:port/dbname?params` (CLOACINA-T-0888).
    ///
    /// Tenant provisioning uses it to give a connection string that points at
    /// the SAME deployment as the admin connection. It does not guess
    /// `localhost:5432`. This field holds NO credentials: the pool already
    /// holds the admin secret. The field holds only the host, the port, the
    /// database and the parameters. `None` for SQLite: SQLite has no user
    /// credentials to give.
    endpoint: Option<String>,
    /// The temporary folder with the file that replaces `:memory:` (or
    /// `sqlite://:memory:`). An `Arc` holds it, so each Database clone keeps
    /// the folder. When the last clone drops, `TempDir` deletes it.
    /// `materialize_sqlite_connection` tells why a real temporary file
    /// replaces an in-memory database.
    #[cfg(feature = "sqlite")]
    _memory_folder: Option<Arc<TempDir>>,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database")
            .field("backend", &self.backend)
            .field("schema", &self.schema)
            .field("role", &self.role)
            .field("endpoint", &self.endpoint)
            .field("pool", &"<connection pool>")
            .finish()
    }
}

/// Reduces a PostgreSQL URL to the parts that are not secret
/// (CLOACINA-T-0888): scheme, host, port, database and query parameters.
/// It removes each `user:password@`.
///
/// Returns `None` when the URL does not parse. The caller then uses its
/// fallback and does not give a half-built string.
#[cfg(feature = "postgres")]
fn endpoint_of(connection_url: &str) -> Option<String> {
    let mut url = url::Url::parse(connection_url).ok()?;
    // Both setters only fail on a "cannot-be-a-base" URL, which a parsed
    // postgres:// URL never is.
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    Some(url.to_string())
}

/// Puts `username` and `password` into an endpoint from `endpoint_of`
/// (CLOACINA-T-0888). The host, the port, the database and the query
/// parameters stay.
///
/// This function is separate from [`Database::tenant_connection_string`].
/// Thus a unit test can check the string without a connection pool.
pub fn inject_credentials(endpoint: &str, username: &str, password: &str) -> Option<String> {
    let mut url = url::Url::parse(endpoint).ok()?;
    url.set_username(username).ok()?;
    // `set_password(Some(""))` would serialize a bare `:` — normalize an empty
    // password to "no password" instead.
    url.set_password(if password.is_empty() {
        None
    } else {
        Some(password)
    })
    .ok()?;
    Some(url.to_string())
}

impl Database {
    /// Creates a database connection pool. It detects the backend from the
    /// connection string:
    /// - `postgres://` or `postgresql://` -> PostgreSQL
    /// - `sqlite://`, file paths, or `:memory:` -> SQLite
    ///
    /// # Arguments
    ///
    /// * `connection_string` - The database connection URL or path
    /// * `database_name` - The database name. PostgreSQL uses it when the URL names no database. SQLite ignores it.
    /// * `max_size` - The maximum number of connections in a PostgreSQL pool. A SQLite pool always has 4.
    ///
    /// # Panics
    ///
    /// Panics if the URL matches no backend of this build, or if the
    /// connection pool cannot start.
    pub fn new(connection_string: &str, database_name: &str, max_size: u32) -> Self {
        Self::new_with_schema(connection_string, database_name, max_size, None)
    }

    /// Creates a database connection pool with an optional schema.
    ///
    /// It detects the backend from the connection string. Only PostgreSQL
    /// uses the schema. SQLite keeps the schema name but ignores it.
    ///
    /// # Arguments
    ///
    /// * `connection_string` - The database connection URL or path
    /// * `database_name` - The database name. PostgreSQL uses it when the URL names no database. SQLite ignores it.
    /// * `max_size` - The maximum number of connections in a PostgreSQL pool. A SQLite pool always has 4.
    /// * `schema` - An optional PostgreSQL schema name that isolates a tenant
    ///
    /// # Panics
    ///
    /// Panics if the URL matches no backend, if the pool cannot start, or if
    /// the schema name is not valid. To get an error, use
    /// [`try_new_with_schema`](Self::try_new_with_schema).
    pub fn new_with_schema(
        connection_string: &str,
        database_name: &str,
        max_size: u32,
        schema: Option<&str>,
    ) -> Self {
        Self::try_new_with_schema(connection_string, database_name, max_size, schema)
            .expect("Failed to create database connection pool")
    }

    /// Creates a database connection pool with an optional schema.
    ///
    /// This version of [`new_with_schema`](Self::new_with_schema) returns an error and does not panic.
    ///
    /// # Arguments
    ///
    /// * `connection_string` - The database connection URL or path
    /// * `database_name` - The database name. PostgreSQL uses it when the URL names no database. SQLite ignores it.
    /// * `max_size` - The maximum number of connections in a PostgreSQL pool. A SQLite pool always has 4.
    /// * `schema` - An optional PostgreSQL schema name that isolates a tenant
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The URL matches no backend of this build
    /// - The schema name is not valid (this check stops SQL injection)
    /// - The URL does not parse, or the connection pool cannot start
    pub fn try_new_with_schema(
        connection_string: &str,
        _database_name: &str,
        max_size: u32,
        schema: Option<&str>,
    ) -> Result<Self, DatabaseError> {
        let backend = BackendType::from_url(connection_string)?;

        // Validate schema name at construction time to prevent SQL injection
        let validated_schema = schema
            .map(|s| validate_schema_name(s).map(|v| v.to_string()))
            .transpose()?;

        #[cfg(all(feature = "postgres", feature = "sqlite"))]
        match backend {
            BackendType::Postgres => {
                let connection_url = Self::build_postgres_url(connection_string, _database_name)?;
                let endpoint_source = connection_url.clone();
                let manager = PgManager::new(connection_url, PgRuntime::Tokio1);
                let pool = PgPool::builder(manager)
                    .max_size(max_size as usize)
                    .runtime(PgRuntime::Tokio1)
                    .wait_timeout(Some(POOL_WAIT_TIMEOUT))
                    .create_timeout(Some(POOL_WAIT_TIMEOUT))
                    .recycle_timeout(Some(POOL_WAIT_TIMEOUT))
                    .build()
                    .map_err(|e| DatabaseError::PoolCreation {
                        backend: "PostgreSQL",
                        source: Box::new(e),
                    })?;

                info!(
                    "PostgreSQL connection pool initialized{}",
                    validated_schema
                        .as_ref()
                        .map_or(String::new(), |s| format!(" with schema '{}'", s))
                );

                Ok(Self {
                    pool: AnyPool::Postgres(pool),
                    backend,
                    schema: validated_schema,
                    role: None,
                    path_head: None,
                    endpoint: endpoint_of(&endpoint_source),
                    #[cfg(feature = "sqlite")]
                    _memory_folder: None,
                })
            }
            BackendType::Sqlite => {
                let (connection_url, memory_folder) =
                    Self::materialize_sqlite_connection(connection_string)?;
                let manager = SqliteManager::new(connection_url, SqliteRuntime::Tokio1);
                // CLOACINA-T-0622: bumped from 1 to 4. The original `=1` was
                // a workaround for diesel's sqlite open path not passing
                // SQLITE_OPEN_URI, which made every new connection to
                // `:memory:` open a fresh private DB. CLOACINA-T-0608 fixed that
                // by materialising `:memory:` as a per-Database tempfile,
                // so every pool connection now opens the same real file.
                // Combined with WAL + `busy_timeout=30000` (applied on
                // every checkout, see `get_sqlite_connection`), multi-
                // connection sqlite is safe. A pool of 1 serialises the
                // executor against the unified scheduler tick (reactor
                // poll + firings pruner, both added under COLLIERY-I-0099/T-0602),
                // which on macOS CI was producing contention severe
                // enough to look like a deadlock.
                let sqlite_pool_size = SQLITE_POOL_SIZE;
                let pool = SqlitePool::builder(manager)
                    .max_size(sqlite_pool_size)
                    .runtime(SqliteRuntime::Tokio1)
                    .wait_timeout(Some(POOL_WAIT_TIMEOUT))
                    .create_timeout(Some(POOL_WAIT_TIMEOUT))
                    .recycle_timeout(Some(POOL_WAIT_TIMEOUT))
                    .build()
                    .map_err(|e| DatabaseError::PoolCreation {
                        backend: "SQLite",
                        source: Box::new(e),
                    })?;

                info!(
                    "SQLite connection pool initialized (size: {})",
                    sqlite_pool_size
                );

                Ok(Self {
                    endpoint: None,
                    pool: AnyPool::Sqlite(pool),
                    backend,
                    schema: validated_schema,
                    role: None,
                    path_head: None,
                    _memory_folder: memory_folder,
                })
            }
        }

        #[cfg(all(feature = "postgres", not(feature = "sqlite")))]
        {
            let _ = backend; // suppress unused warning
            let connection_url = Self::build_postgres_url(connection_string, _database_name)?;
            let endpoint_source = connection_url.clone();
            let manager = PgManager::new(connection_url, PgRuntime::Tokio1);
            let pool = PgPool::builder(manager)
                .max_size(max_size as usize)
                .runtime(PgRuntime::Tokio1)
                .wait_timeout(Some(POOL_WAIT_TIMEOUT))
                .create_timeout(Some(POOL_WAIT_TIMEOUT))
                .recycle_timeout(Some(POOL_WAIT_TIMEOUT))
                .build()
                .map_err(|e| DatabaseError::PoolCreation {
                    backend: "PostgreSQL",
                    source: Box::new(e),
                })?;

            info!(
                "PostgreSQL connection pool initialized{}",
                validated_schema
                    .as_ref()
                    .map_or(String::new(), |s| format!(" with schema '{}'", s))
            );

            return Ok(Self {
                pool,
                backend: BackendType::Postgres,
                schema: validated_schema,
                role: None,
                path_head: None,
                endpoint: endpoint_of(&endpoint_source),
                #[cfg(feature = "sqlite")]
                _memory_folder: None,
            });
        }

        #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
        {
            let _ = backend; // suppress unused warning
            let (connection_url, memory_folder) =
                Self::materialize_sqlite_connection(connection_string)?;
            let manager = SqliteManager::new(connection_url, SqliteRuntime::Tokio1);
            let sqlite_pool_size = SQLITE_POOL_SIZE;
            let pool = SqlitePool::builder(manager)
                .max_size(sqlite_pool_size)
                .runtime(SqliteRuntime::Tokio1)
                .wait_timeout(Some(POOL_WAIT_TIMEOUT))
                .create_timeout(Some(POOL_WAIT_TIMEOUT))
                .recycle_timeout(Some(POOL_WAIT_TIMEOUT))
                .build()
                .map_err(|e| DatabaseError::PoolCreation {
                    backend: "SQLite",
                    source: Box::new(e),
                })?;

            info!(
                "SQLite connection pool initialized (size: {})",
                sqlite_pool_size
            );

            return Ok(Self {
                pool,
                backend: BackendType::Sqlite,
                schema: validated_schema,
                role: None,
                path_head: None,
                endpoint: None,
                _memory_folder: memory_folder,
            });
        }
    }

    /// Returns the detected backend type.
    pub fn backend(&self) -> BackendType {
        self.backend
    }

    /// Returns the schema name if set.
    pub fn schema(&self) -> Option<&str> {
        self.schema.as_deref()
    }

    /// Returns this pool, where each PostgreSQL checkout takes `role` with
    /// `SET ROLE` next to its `search_path` (CLOACINA-T-1080). The connection
    /// stays the connected user (`session_user`). `current_user` is `role`,
    /// and Postgres checks each query against the rights of `role`. The
    /// connected user must be a member of `role` that can `SET ROLE` to it.
    ///
    /// Only a pool that sets a `search_path` takes the role: one with a
    /// tenant schema, or one with [`Self::with_search_path_head`]. Any other
    /// pool gets an error.
    ///
    /// # Errors
    ///
    /// Returns `DatabaseError::InvalidRole` when `role` is not a valid role name.
    /// It also returns `DatabaseError::InvalidRole` when the pool has no tenant schema and no search path head.
    pub fn with_session_role(mut self, role: &str) -> Result<Self, DatabaseError> {
        let role = validate_role_name(role)?.to_string();
        if self.schema.is_none() && self.path_head.is_none() {
            return Err(DatabaseError::InvalidRole(format!(
                "{role} (a session role needs a schema)"
            )));
        }
        self.role = Some(role);
        Ok(self)
    }

    /// Returns this pool (with no tenant schema), where each PostgreSQL
    /// checkout runs `SET search_path TO <head>, public` (CLOACINA-T-1080).
    /// When `head` is `public`, it runs `SET search_path TO public`.
    /// [`Self::schema`] stays `None`: the pool is not a tenant's. The
    /// server's admin pool takes `cloacina_global`, so Postgres finds the
    /// global tables there before `public`. The server's pool of `public`
    /// takes `public`.
    ///
    /// # Errors
    ///
    /// Returns `DatabaseError::Schema` when `head` is not `public` and not a valid schema name.
    /// It also returns `DatabaseError::Schema` when the pool has a tenant schema.
    pub fn with_search_path_head(mut self, head: &str) -> Result<Self, DatabaseError> {
        if head != "public" {
            validate_schema_name(head)?;
        }
        if self.schema.is_some() {
            return Err(DatabaseError::Schema(SchemaError::InvalidCharacters(
                format!("{head} (a pool with a tenant schema has its own search_path)"),
            )));
        }
        self.path_head = Some(head.to_string());
        Ok(self)
    }

    /// The schema the `search_path` of each checkout names first, for a pool
    /// with no tenant schema (CLOACINA-T-1080).
    pub fn search_path_head(&self) -> Option<&str> {
        self.path_head.as_deref()
    }

    /// The role each checkout takes with `SET ROLE`, if any
    /// (CLOACINA-T-1080).
    pub fn session_role(&self) -> Option<&str> {
        self.role.as_deref()
    }

    /// Builds a connection string for `username` and `password` that points
    /// at the SAME deployment as this pool (CLOACINA-T-0888).
    ///
    /// The host, the port, the database and the query parameters come from
    /// the admin URL. Thus a tenant credential works on any deployment: the
    /// dev stack on 15432, a remote host, or a database with a different name.
    /// Only the credentials change.
    ///
    /// Returns `None` for SQLite, which has no user credentials. Also returns
    /// `None` when the pool has no endpoint. The caller then decides what to
    /// do. It does not get a string that looks right but is wrong.
    pub fn tenant_connection_string(&self, username: &str, password: &str) -> Option<String> {
        inject_credentials(self.endpoint.as_deref()?, username, password)
    }

    /// Returns a clone of the connection pool.
    pub fn pool(&self) -> AnyPool {
        self.pool.clone()
    }

    /// The same as `pool()`. It stays for backward compatibility.
    pub fn get_connection(&self) -> AnyPool {
        self.pool.clone()
    }

    /// Closes the connection pool and releases its idle connections.
    ///
    /// After this call, each request for a connection from the pool fails at
    /// once. This includes the requests that wait now. Call it at shutdown,
    /// so that the database server gets its connections back. A connection
    /// that a task holds stays open until the task gives it back: see
    /// [`Self::close_and_wait`].
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let db = Database::new("postgres://localhost/mydb", "mydb", 10)?;
    /// // ... use database ...
    /// db.close(); // Release all connections
    /// ```
    pub fn close(&self) {
        tracing::info!("Closing database connection pool");
        self.pool.close();
    }

    /// The connections of the pool, idle and in use.
    pub fn open_connections(&self) -> usize {
        #[cfg(all(feature = "postgres", feature = "sqlite"))]
        {
            match &self.pool {
                AnyPool::Postgres(p) => p.status().size,
                AnyPool::Sqlite(p) => p.status().size,
            }
        }
        #[cfg(not(all(feature = "postgres", feature = "sqlite")))]
        {
            self.pool.status().size
        }
    }

    /// Closes the pool, then waits up to `max` for the connections in use to
    /// come back and close (CLOACINA-T-1363). `close` drops only the idle
    /// ones; a connection that a task still holds stays open until the task
    /// gives it back. Gives the count of connections still open at the end.
    pub async fn close_and_wait(&self, max: std::time::Duration) -> usize {
        self.close();
        let deadline = std::time::Instant::now() + max;
        loop {
            let open = self.open_connections();
            if open == 0 || std::time::Instant::now() >= deadline {
                return open;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// Builds a PostgreSQL connection URL.
    ///
    /// A database name in `base_url` wins (for example,
    /// `postgres://host/mydb`). The function uses the `database_name`
    /// parameter only when the URL names no database (an empty path or `/`).
    /// It also adds `gssencmode=disable` when the URL does not set `gssencmode`.
    ///
    /// Thus `--database-url postgres://…/mydb` connects to `mydb`, not to the
    /// `database_name` of the caller. The server passes `"cloacina"` there
    /// (CLOACINA-T-0649).
    fn build_postgres_url(base_url: &str, database_name: &str) -> Result<String, url::ParseError> {
        let mut url = Url::parse(base_url)?;
        let has_explicit_db = !url.path().trim_start_matches('/').is_empty();
        if !has_explicit_db {
            url.set_path(database_name);
        }
        // CLOACINA-T-0910: default `gssencmode=disable` (caller's explicit value
        // wins). libpq's GSSAPI negotiation walks libkrb5 init on every new
        // connection, which is getenv-heavy — and glibc's getenv is unlocked,
        // so it segfaults if ANY other thread setenv/putenv's concurrently
        // (e.g. Python `os.environ[...] = ...` while a pool thread opens a
        // connection). This was the rotating CI segfault class: symbolized
        // core showed SIGSEGV in __GI_getenv("KRB5_TRACE") under
        // PQconnectdb ← deadpool Manager::create on a tokio blocking thread.
        // Disabling GSS encryption skips the krb5 path entirely; anyone who
        // actually needs GSSAPI sets gssencmode explicitly in their URL.
        let has_gssencmode = url.query_pairs().any(|(k, _)| k == "gssencmode");
        if !has_gssencmode {
            url.query_pairs_mut().append_pair("gssencmode", "disable");
        }
        Ok(url.to_string())
    }

    /// Turns a SQLite connection string into a URL and an optional owner of
    /// a temporary file.
    ///
    /// The function replaces `:memory:` (with or without the `sqlite://`
    /// prefix) with a temporary file on disk, one for each Database. Diesel
    /// 2.3+ sets `SQLITE_OPEN_URI` and changes a `sqlite://` prefix to `file:`.
    /// But this crate removes the scheme before Diesel reads the string. Thus
    /// SQLite always opens the path as it is. The temporary file is the
    /// reliable way to let many connections share one database here.
    ///
    /// The function drops the query parameters after a `sqlite://` scheme
    /// and logs a warning. This code does not read them. Each connection
    /// sets WAL and busy_timeout as pragmas. Before CLOACINA-T-0912, the
    /// parameters went into the file name on disk (`app.db?mode=rwc`). A
    /// path with no scheme stays the same, byte for byte.
    ///
    /// The Database must hold the returned `TempDir` for its full life.
    /// The Database keeps it in an `Arc` on `Self`, so all clones share it.
    /// The folder goes away only when the last clone drops. It holds the
    /// `-wal` and `-shm` files of SQLite too. A connection that closes after
    /// the delete of the database file leaves them (CLOACINA-T-1369).
    ///
    /// Returns `(url, Some(handle))` for `:memory:`. Otherwise it returns
    /// `(url, None)`, and the file path stays the same.
    #[cfg(feature = "sqlite")]
    fn materialize_sqlite_connection(
        connection_string: &str,
    ) -> Result<(String, Option<Arc<TempDir>>), DatabaseError> {
        let (stripped, had_scheme) = match connection_string.strip_prefix("sqlite://") {
            Some(rest) => (rest, true),
            None => (connection_string, false),
        };
        let stripped = if had_scheme {
            match stripped.split_once('?') {
                Some((path, params)) => {
                    warn!(
                        "ignoring query parameters in sqlite:// URL (they are not \
                         interpreted; WAL + busy_timeout are set automatically): ?{}",
                        params
                    );
                    path
                }
                None => stripped,
            }
        } else {
            stripped
        };
        if stripped != ":memory:" {
            return Ok((stripped.to_string(), None));
        }

        // The path is stable across the connections that the pool opens.
        let folder = TempDir::new().map_err(|e| DatabaseError::PoolCreation {
            backend: "SQLite",
            source: Box::new(e),
        })?;
        let path = folder
            .path()
            .join("cloacina.db")
            .to_str()
            .ok_or_else(|| DatabaseError::PoolCreation {
                backend: "SQLite",
                source: Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "tempfile path is not valid UTF-8",
                )),
            })?
            .to_string();
        info!(
            "SQLite `:memory:` substituted with tempfile path '{}' (per-Database, cleaned on drop)",
            path
        );
        Ok((path, Some(Arc::new(folder))))
    }

    /// Runs the pending database migrations of the backend.
    ///
    /// PostgreSQL migrations run under the migration lock. SQLite migrations
    /// run with the release guard, after the method sets busy_timeout and WAL.
    ///
    /// # Errors
    ///
    /// Returns an error text when it cannot get a connection from the pool.
    /// It also returns an error text when a pragma statement or a migration fails.
    pub async fn run_migrations(&self) -> Result<(), String> {
        #[cfg(all(feature = "postgres", feature = "sqlite"))]
        match &self.pool {
            AnyPool::Postgres(pool) => {
                let conn = pool.get().await.map_err(|e| e.to_string())?;
                // Under the migration lock: a second process that starts
                // at the same moment waits, then finds nothing pending
                // (CLOACINA-T-1042).
                conn.interact(|conn| {
                    crate::database::migration_lock::run_pending_postgres_migrations_locked(conn)
                        .map(|_| ())
                })
                .await
                .map_err(|e| format!("Failed to run migrations: {}", e))??;
            }
            AnyPool::Sqlite(pool) => {
                let conn = pool.get().await.map_err(|e| e.to_string())?;
                conn.interact(|conn| {
                    use diesel::prelude::*;

                    // busy_timeout first: SQLite then waits up to 30 s for a
                    // lock, also for the WAL switch below. Another runner on
                    // the file (one that is shutting down) can hold a lock
                    // for a moment (CLOACINA-T-1363).
                    diesel::sql_query("PRAGMA busy_timeout=30000;")
                        .execute(conn)
                        .map_err(|e| format!("Failed to set busy_timeout: {}", e))?;
                    // WAL mode allows concurrent reads during writes
                    diesel::sql_query("PRAGMA journal_mode=WAL;")
                        .execute(conn)
                        .map_err(|e| format!("Failed to set WAL mode: {}", e))?;

                    // With the release guard (CLOACINA-T-1087).
                    crate::database::schema_release::run_pending_sqlite_migrations_guarded(conn)
                        .map(|_| ())
                })
                .await
                .map_err(|e| format!("Failed to run migrations: {}", e))??;
            }
        }

        #[cfg(all(feature = "postgres", not(feature = "sqlite")))]
        {
            let conn = self.pool.get().await.map_err(|e| e.to_string())?;
            conn.interact(|conn| {
                crate::database::migration_lock::run_pending_postgres_migrations_locked(conn)
                    .map(|_| ())
            })
            .await
            .map_err(|e| format!("Failed to run migrations: {}", e))?
            .map_err(|e| e)?;
        }

        #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
        {
            let conn = self.pool.get().await.map_err(|e| e.to_string())?;
            conn.interact(|conn| {
                use diesel::prelude::*;

                // busy_timeout first, so the WAL switch waits for a lock
                // (CLOACINA-T-1363).
                diesel::sql_query("PRAGMA busy_timeout=30000;")
                    .execute(conn)
                    .map_err(|e| format!("Failed to set busy_timeout: {}", e))?;
                diesel::sql_query("PRAGMA journal_mode=WAL;")
                    .execute(conn)
                    .map_err(|e| format!("Failed to set WAL mode: {}", e))?;

                // With the release guard (CLOACINA-T-1087).
                crate::database::schema_release::run_pending_sqlite_migrations_guarded(conn)
                    .map(|_| ())
            })
            .await
            .map_err(|e| format!("Failed to run migrations: {}", e))?
            .map_err(|e| e)?;
        }

        Ok(())
    }

    /// Sets up the PostgreSQL schema of a tenant.
    ///
    /// Creates the schema if it does not exist and runs the migrations in it.
    /// Only a schema that does not exist needs the `CREATE` right on the
    /// database.
    /// Returns an error on a SQLite backend, or if the schema name is not
    /// valid. The name check stops SQL injection.
    ///
    /// # Security
    /// The method validates the schema name before it uses the name in SQL.
    /// The name can hold only ASCII letters, digits and underscores.
    ///
    /// # Errors
    ///
    /// Returns an error text when `schema` is not a valid schema name, or when the backend is SQLite.
    /// It also returns an error text when it cannot get a connection.
    /// It also returns an error text when a statement or a migration fails.
    /// It also returns an error text when the role of the connection cannot use the schema.
    #[cfg(feature = "postgres")]
    pub async fn setup_schema(&self, schema: &str) -> Result<(), String> {
        use diesel::prelude::*;

        // Validate schema name to prevent SQL injection
        let validated_schema = validate_schema_name(schema).map_err(|e| e.to_string())?;

        #[cfg(all(feature = "postgres", feature = "sqlite"))]
        let pool = match &self.pool {
            AnyPool::Postgres(pool) => pool,
            AnyPool::Sqlite(_) => {
                return Err("Schema setup is not supported for SQLite".to_string());
            }
        };

        #[cfg(all(feature = "postgres", not(feature = "sqlite")))]
        let pool = &self.pool;

        let conn = pool.get().await.map_err(|e| e.to_string())?;

        let schema_name = validated_schema.to_string();
        let schema_name_clone = schema_name.clone();

        // CLOACINA-T-1702: PostgreSQL asks for the CREATE right on the
        // database for `CREATE SCHEMA IF NOT EXISTS`, also when the schema
        // exists. The user of one tenant does not have that right.
        conn.interact(move |conn| {
            if schema_exists(conn, &schema_name)? {
                return Ok(0);
            }
            let create_schema_sql = format!("CREATE SCHEMA IF NOT EXISTS {}", schema_name);
            diesel::sql_query(&create_schema_sql).execute(conn)
        })
        .await
        .map_err(|e| format!("Failed to create schema: {}", e))?
        .map_err(|e| format!("Failed to create schema: {}", e))?;

        // Set search path for migrations
        conn.interact(move |conn| {
            let set_search_path_sql = format!("SET search_path TO {}, public", schema_name_clone);
            diesel::sql_query(&set_search_path_sql).execute(conn)
        })
        .await
        .map_err(|e| format!("Failed to set search path: {}", e))?
        .map_err(|e| format!("Failed to set search path: {}", e))?;

        // CLOACINA-T-1686: a role that cannot use the schema gets the tables
        // of `public` from this search path. Then the migrations below would
        // run in `public`.
        let current = probe_current_schema(&conn)
            .await
            .map_err(|e| format!("Failed to read the search path: {}", e))?
            .map_err(|e| format!("Failed to read the search path: {}", e))?
            .s;
        if current.as_deref() != Some(folded_schema_name(validated_schema).as_str()) {
            return Err(format!(
                "Failed to set search path: {}",
                schema_not_first_cause(validated_schema, current.as_deref())
            ));
        }

        // Run migrations in the schema
        // The search path above names the schema, so its own
        // `__diesel_schema_migrations` table is the one read. Under the
        // migration lock, as for the public schema (CLOACINA-T-1042).
        conn.interact(|conn| {
            crate::database::migration_lock::run_pending_postgres_migrations_locked(conn)
                .map(|_| ())
        })
        .await
        .map_err(|e| format!("Failed to run migrations in schema: {}", e))??;

        info!("Schema '{}' set up successfully", schema);
        Ok(())
    }

    /// Gets a PostgreSQL connection from the pool and prepares its session.
    ///
    /// The method exists only with the `postgres` feature. Each checkout
    /// runs one of the steps below. The pool kind selects the step.
    ///
    /// # Backends
    ///
    /// - PostgreSQL, a pool with a tenant schema: the method runs
    ///   `SET search_path TO <schema>, public`.
    /// - PostgreSQL, a pool with a search path head and no tenant schema
    ///   ([`Self::with_search_path_head`]): the method runs
    ///   `SET search_path TO <head>, public`. When the head is `public`, it
    ///   runs `SET search_path TO public`.
    /// - PostgreSQL, any other pool: the method runs no `SET`. The connection
    ///   keeps the default `search_path` of the server.
    /// - SQLite: the method gives no connection. SQLite has no schemas and no
    ///   search path. A SQLite database keeps its schema name, but no SQL
    ///   uses the name. With the two features, the method returns an error.
    ///   Use [`Self::get_sqlite_connection`] for SQLite.
    ///
    /// When the pool has a session role ([`Self::with_session_role`]), the
    /// same batch also runs `SET ROLE` and sets `application_name` to the
    /// role.
    ///
    /// # Invariants
    ///
    /// - The method gives a connection only when each `SET` succeeded.
    /// - Each checkout of a tenant pool or a pool with a head runs the `SET`
    ///   again. A connection from the pool can keep the session state of an
    ///   earlier checkout. The new `SET` replaces that state.
    /// - The method validates the tenant schema name again before it uses
    ///   the name in SQL. This check stops SQL injection. The constructors
    ///   validate the schema, the head and the role first.
    /// - When the strict search path flag is on, as it is by default
    ///   ([`set_strict_search_path`]), the method reads `current_schema()`
    ///   and `current_user` after the `SET`. For a tenant pool, it compares
    ///   the schema, and the role when the pool has one. For a pool with a
    ///   head, it compares only the role, and only when the pool has one.
    ///
    /// # Errors
    ///
    /// - A SQLite database (the two features on): an error that names
    ///   SQLite.
    /// - The pool gives no connection: the error of the pool.
    /// - A failed `SET`: a `PoolError::Backend` with the text
    ///   `search_path setup failed for tenant '<name>': <cause>`. The name
    ///   is the tenant schema or the head.
    /// - A tenant schema name that is not valid: the same error.
    /// - A strict check that finds a different schema or role: the same
    ///   error. A tenant schema that does not exist, or that the role cannot
    ///   use, is such a case: `current_schema()` is then `public`.
    ///
    /// The method logs a failed `SET`. The pool can have a session role.
    /// Then a failed `SET` or a different role from the strict check sets
    /// `application_name` of the connection to the failed mark
    /// ([`failed_role_application_name`]).
    ///
    /// # Locking
    ///
    /// The method holds no lock of its own. It waits for a free connection
    /// of the pool, for 30 seconds at most. Each SQL step runs on a blocking
    /// thread with `interact`, and only this call uses the connection. The
    /// strict flag is an atomic value. The method reads it with no lock.
    /// After an error, the method drops the connection: the connection goes
    /// back to the pool, and the next checkout runs the `SET` again.
    #[cfg(feature = "postgres")]
    pub async fn get_connection_with_schema(
        &self,
    ) -> Result<
        deadpool::managed::Object<PgManager>,
        deadpool::managed::PoolError<deadpool_diesel::Error>,
    > {
        let conn = self
            .postgres_pool("get_connection_with_schema")?
            .get()
            .await?;

        match (&self.schema, &self.path_head) {
            (Some(schema), _) => {
                self.set_tenant_search_path(&conn, schema).await?;
            }
            // CLOACINA-T-1080: a pool with no tenant schema and a search_path
            // head (the server's admin pool, the server's pool of `public`).
            (None, Some(head)) => {
                self.set_head_search_path(&conn, head).await?;
            }
            (None, None) => {}
        }
        Ok(conn)
    }

    /// The step of a pool with a search path head and no tenant schema
    /// (CLOACINA-T-1080). It runs the `SET` of the head and of the session
    /// role. When the strict flag is on and the pool has a role, it checks
    /// `current_user`. An error means: do not give the connection.
    #[cfg(feature = "postgres")]
    async fn set_head_search_path(
        &self,
        conn: &PgConnectionObject,
        head: &str,
    ) -> Result<(), PgPoolError> {
        let path = if head == "public" {
            "public".to_string()
        } else {
            format!("{head}, public")
        };
        let role = self.role.clone();
        let set_result = conn
            .interact(move |conn| {
                use diesel::connection::SimpleConnection;
                match role {
                    None => conn.batch_execute(&format!("SET search_path TO {path}")),
                    // CLOACINA-T-1170: `application_name` names the
                    // role, in the same batch as `SET ROLE`.
                    Some(role) => conn.batch_execute(&format!(
                        "SET search_path TO {path}; SET ROLE \"{role}\"; \
                         SET application_name TO '{}'",
                        session_role_application_name(&role)
                    )),
                }
            })
            .await;
        let failed = match set_result {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e.to_string()),
            Err(e) => Some(e.to_string()),
        };
        if let Some(cause) = failed {
            tracing::error!(
                search_path_head = %head,
                error = %cause,
                "SET search_path failed; rejecting connection (CLOACINA-T-1080)"
            );
            if let Some(ref role) = self.role {
                mark_role_failed(conn, role).await;
            }
            return Err(search_path_pool_error(head, &cause));
        }
        match (is_strict_search_path(), self.role.clone()) {
            (true, Some(expected)) => check_head_session_role(conn, head, expected).await,
            _ => Ok(()),
        }
    }

    /// The step of a pool with a tenant schema (CLOACINA-T-0582). It
    /// validates the schema name again and runs the `SET` of the schema and
    /// of the session role. When the strict flag is on, it checks
    /// `current_schema()` and `current_user`. An error means: do not give
    /// the connection.
    #[cfg(feature = "postgres")]
    async fn set_tenant_search_path(
        &self,
        conn: &PgConnectionObject,
        schema: &str,
    ) -> Result<(), PgPoolError> {
        use diesel::prelude::*;

        // Validate schema name to prevent SQL injection.
        // Already validated at construction; re-validate as defense in depth.
        // CLOACINA-T-0582: a re-validation failure means the tenant schema
        // name was tampered with after pool construction. Fail closed, do
        // not return the conn.
        let validated_schema = validate_schema_name(schema)
            .map_err(|e| search_path_pool_error(schema, &format!("{}", e)))?
            .to_string();

        // CLOACINA-T-0582: previously this was `let _ = conn.interact(...)`
        // which silently masked SET failures and routed subsequent queries
        // to the default search_path (typically `public` + admin schema).
        // Fail closed instead: propagate the error and do not give the
        // connection.
        let schema_name = validated_schema.clone();
        // CLOACINA-T-1080: with a session role, `SET ROLE` goes in the
        // same call. The name was checked at `with_session_role`.
        let role = self.role.clone();
        let set_result: Result<Result<(), diesel::result::Error>, _> = conn
            .interact(move |conn| {
                use diesel::connection::SimpleConnection;
                let set_search_path_sql = format!("SET search_path TO {}, public", schema_name);
                match role {
                    None => diesel::sql_query(&set_search_path_sql)
                        .execute(conn)
                        .map(|_| ()),
                    // CLOACINA-T-1170: `application_name` names the
                    // role, in the same batch as `SET ROLE`.
                    Some(role) => conn.batch_execute(&format!(
                        "{set_search_path_sql}; SET ROLE \"{role}\"; \
                         SET application_name TO '{}'",
                        session_role_application_name(&role)
                    )),
                }
            })
            .await;
        match set_result {
            Ok(Ok(_)) => { /* SET succeeded */ }
            Ok(Err(diesel_err)) => {
                tracing::error!(
                    tenant_schema = %validated_schema,
                    error = %diesel_err,
                    "SET search_path failed; rejecting tenant-scoped connection (CLOACI-T-0582)"
                );
                if let Some(ref role) = self.role {
                    mark_role_failed(conn, role).await;
                }
                return Err(search_path_pool_error(
                    &validated_schema,
                    &format!("{}", diesel_err),
                ));
            }
            Err(interact_err) => {
                tracing::error!(
                    tenant_schema = %validated_schema,
                    error = %interact_err,
                    "SET search_path interact failed; rejecting connection (CLOACI-T-0582)"
                );
                return Err(search_path_pool_error(
                    &validated_schema,
                    &format!("{}", interact_err),
                ));
            }
        }

        // CLOACINA-T-0582: defense-in-depth check, gated by the process-wide
        // strict-search-path flag.
        if is_strict_search_path() {
            check_tenant_search_path(conn, validated_schema, self.role.clone()).await?;
        }
        Ok(())
    }

    /// Whether the tenant schema of this pool exists in the database
    /// (CLOACINA-T-1626). `None`: the pool has no tenant schema, or the
    /// database is SQLite.
    ///
    /// `SET search_path TO <schema>, public` succeeds for a schema that does
    /// not exist, and each table name then resolves in `public`. A process
    /// that must not read `public` in place of its tenant calls this method
    /// first. The connection of this method does not run the `SET` or the
    /// strict check. So the method also answers when the schema is absent
    /// and the strict flag is on.
    ///
    /// # Errors
    /// A message when the pool gives no connection or the query fails.
    #[cfg(feature = "postgres")]
    pub async fn tenant_schema_exists(&self) -> Result<Option<bool>, String> {
        let Some(schema) = self.schema.clone() else {
            return Ok(None);
        };
        #[cfg(feature = "sqlite")]
        let pool = match &self.pool {
            AnyPool::Postgres(pool) => pool,
            AnyPool::Sqlite(_) => return Ok(None),
        };
        #[cfg(not(feature = "sqlite"))]
        let pool = &self.pool;

        let conn = pool.get().await.map_err(|e| e.to_string())?;
        conn.interact(move |conn| {
            schema_exists(conn, &schema)
                .map(Some)
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// The PostgreSQL pool, for the method `method`.
    #[cfg(feature = "postgres")]
    #[cfg_attr(not(feature = "sqlite"), allow(unused_variables))]
    fn postgres_pool(&self, method: &str) -> Result<&PgPool, PgPoolError> {
        #[cfg(feature = "sqlite")]
        return match &self.pool {
            AnyPool::Postgres(pool) => Ok(pool),
            AnyPool::Sqlite(_) => Err(wrong_backend_pool_error(method, "PostgreSQL", "SQLite")),
        };

        #[cfg(not(feature = "sqlite"))]
        Ok(&self.pool)
    }

    /// The name of the PostgreSQL database that this pool connects to, as
    /// `current_database()` gives it. A pooler can use a name that is not the
    /// one in the URL. The names of the build role and the server role of a
    /// tenant hold it ([`crate::database::build_role_name`],
    /// CLOACINA-A-0030).
    ///
    /// The method takes a connection of the pool and sets no search path and
    /// no role on it.
    ///
    /// # Errors
    ///
    /// Returns `DatabaseError::PoolCreation` with the cause when the database is SQLite, when the pool gives no connection, or when the query fails.
    #[cfg(feature = "postgres")]
    pub async fn database_name(&self) -> Result<String, DatabaseError> {
        use diesel::prelude::*;

        #[derive(diesel::QueryableByName)]
        struct NameRow {
            #[diesel(sql_type = diesel::sql_types::Text)]
            name: String,
        }

        fn failed(e: impl std::error::Error + Send + Sync + 'static) -> DatabaseError {
            DatabaseError::PoolCreation {
                backend: "PostgreSQL",
                source: Box::new(e),
            }
        }

        let conn = self
            .postgres_pool("database_name")
            .map_err(failed)?
            .get()
            .await
            .map_err(failed)?;
        conn.interact(|conn| {
            diesel::sql_query("SELECT current_database()::text AS name").get_result::<NameRow>(conn)
        })
        .await
        .map_err(|e| failed(std::io::Error::other(e.to_string())))?
        .map(|row| row.name)
        .map_err(failed)
    }

    /// Gets a PostgreSQL connection.
    ///
    /// Same as [`Self::get_connection_with_schema`].
    ///
    /// # Errors
    /// When the database is SQLite (both features on), an error that names
    /// SQLite. Also the errors of [`Self::get_connection_with_schema`].
    #[cfg(feature = "postgres")]
    pub async fn get_postgres_connection(
        &self,
    ) -> Result<
        deadpool::managed::Object<PgManager>,
        deadpool::managed::PoolError<deadpool_diesel::Error>,
    > {
        self.get_connection_with_schema().await
    }

    /// Gets a SQLite connection. At each checkout, it sets the pragmas
    /// busy_timeout and WAL again.
    ///
    /// # Errors
    /// When the database is PostgreSQL (both features on), an error that names
    /// PostgreSQL. Also an error from the pool.
    #[cfg(feature = "sqlite")]
    pub async fn get_sqlite_connection(
        &self,
    ) -> Result<
        deadpool::managed::Object<SqliteManager>,
        deadpool::managed::PoolError<deadpool_diesel::Error>,
    > {
        #[cfg(all(feature = "postgres", feature = "sqlite"))]
        let pool = match &self.pool {
            AnyPool::Sqlite(pool) => pool,
            AnyPool::Postgres(_) => {
                return Err(wrong_backend_pool_error(
                    "get_sqlite_connection",
                    "SQLite",
                    "PostgreSQL",
                ));
            }
        };

        #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
        let pool = &self.pool;

        let conn = pool.get().await?;
        // Ensure SQLite pragmas are set on every checkout — pragmas are per-connection
        // and may be lost if the pool recycles the connection.
        conn.interact(|conn| {
            use diesel::prelude::*;
            // busy_timeout first, so the WAL switch waits for a lock
            // (CLOACINA-T-1363).
            let _ = diesel::sql_query("PRAGMA busy_timeout=30000;").execute(conn);
            let _ = diesel::sql_query("PRAGMA journal_mode=WAL;").execute(conn);
        })
        .await
        .ok();
        Ok(conn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1475: on a SQLite database, the PostgreSQL connection
    /// methods return an error that names SQLite; they do not panic.
    #[cfg(all(feature = "postgres", feature = "sqlite"))]
    #[tokio::test]
    async fn postgres_connection_methods_on_sqlite_return_an_error() {
        let db = Database::new(":memory:", "", 1);
        assert_eq!(db.backend(), BackendType::Sqlite);

        let err = db
            .get_connection_with_schema()
            .await
            .err()
            .expect("get_connection_with_schema on SQLite must fail");
        let s = format!("{err}");
        assert!(s.contains("SQLite"), "the error must name SQLite: {s}");

        let err = db
            .get_postgres_connection()
            .await
            .err()
            .expect("get_postgres_connection on SQLite must fail");
        let s = format!("{err}");
        assert!(s.contains("SQLite"), "the error must name SQLite: {s}");
    }

    /// CLOACINA-T-1443: a SQLite database keeps a schema name but sets no
    /// search path. `get_connection_with_schema` returns the same error as
    /// with no schema, and `get_sqlite_connection` gives a connection.
    #[cfg(all(feature = "postgres", feature = "sqlite"))]
    #[tokio::test]
    async fn a_sqlite_database_with_a_schema_has_no_schema_connection() {
        let db = Database::new_with_schema(":memory:", "", 1, Some("tenant_a"));
        assert_eq!(db.schema(), Some("tenant_a"));

        let err = db
            .get_connection_with_schema()
            .await
            .err()
            .expect("get_connection_with_schema on SQLite must fail");
        let s = format!("{err}");
        assert!(
            s.contains("get_connection_with_schema needs a PostgreSQL database"),
            "{s}"
        );
        assert!(db.get_sqlite_connection().await.is_ok());
    }

    /// CLOACINA-T-1475: on a PostgreSQL database, the SQLite connection method
    /// returns an error that names PostgreSQL; it does not panic. The pool
    /// connects on first use, so the test needs no server.
    #[cfg(all(feature = "postgres", feature = "sqlite"))]
    #[tokio::test]
    async fn sqlite_connection_method_on_postgres_returns_an_error() {
        let db = Database::new("postgres://user:pw@192.0.2.1:5432/none", "none", 1);
        assert_eq!(db.backend(), BackendType::Postgres);

        let err = db
            .get_sqlite_connection()
            .await
            .err()
            .expect("get_sqlite_connection on PostgreSQL must fail");
        let s = format!("{err}");
        assert!(
            s.contains("PostgreSQL"),
            "the error must name PostgreSQL: {s}"
        );
    }

    /// CLOACINA-T-1170: the `application_name` of a connection names its
    /// session role. A failed role gets the `failed:` mark. Both fit in 63 bytes.
    #[test]
    fn the_application_name_names_the_session_role() {
        assert_eq!(
            session_role_application_name("acme$server$db"),
            "acme$server$db"
        );
        assert_eq!(
            failed_role_application_name("acme$server$db"),
            "failed:acme$server$db"
        );
        let long = format!("{}$server$0123456789ab", "a".repeat(43));
        assert_eq!(long.len(), 63);
        let failed = failed_role_application_name(&long);
        assert_eq!(failed.len(), 63);
        assert!(failed.starts_with("failed:aaaa"), "{failed}");
    }

    // CLOACINA-T-0888: the endpoint carried on `Database` must reduce a resolved
    // admin URL to its non-secret coordinates, and a tenant credential built
    // from it must round-trip to the SAME deployment.
    #[cfg(feature = "postgres")]
    mod tenant_endpoint {
        use super::*;

        /// The main case of CLOACINA-T-0888: the tenant credential keeps a
        /// deployment that is not the default. It does not become
        /// `localhost:5432/cloacina`.
        #[test]
        fn non_default_deployment_round_trips() {
            let endpoint =
                endpoint_of("postgresql://admin:s3cret@db.internal:15432/analytics").unwrap();
            let s = inject_credentials(&endpoint, "acme_user", "pw").unwrap();

            assert!(s.starts_with("postgresql://acme_user:pw@"), "creds: {s}");
            assert!(s.contains("db.internal:15432"), "host/port lost: {s}");
            assert!(s.contains("/analytics"), "dbname lost: {s}");
            assert!(!s.contains("localhost"), "hardcoded host leaked: {s}");
        }

        /// The struct must not keep the admin password. The pool already
        /// holds it, and this field holds only the host, port and database.
        #[test]
        fn endpoint_strips_admin_credentials() {
            let e = endpoint_of("postgresql://admin:s3cret@db.internal:15432/analytics").unwrap();
            assert!(!e.contains("s3cret"), "admin password retained: {e}");
            assert!(!e.contains("admin"), "admin username retained: {e}");
            // An emptied userinfo must not serialize as a dangling `@`.
            assert!(e.starts_with("postgresql://db.internal"), "malformed: {e}");
        }

        /// CLOACINA-T-0910 sets `gssencmode=disable` on the admin URL by default.
        /// Parameters like that one and sslmode must reach the tenant too.
        /// If not, the tenant connection acts differently from the admin connection.
        #[test]
        fn query_parameters_are_preserved() {
            let e = endpoint_of("postgresql://a:b@host:5432/db?sslmode=require&gssencmode=disable")
                .unwrap();
            let s = inject_credentials(&e, "t", "p").unwrap();
            assert!(s.contains("sslmode=require"), "sslmode lost: {s}");
            assert!(s.contains("gssencmode=disable"), "gssencmode lost: {s}");
        }

        /// An empty password must not serialize a bare `user:@host`.
        #[test]
        fn empty_password_omits_the_colon() {
            let e = endpoint_of("postgresql://a:b@host:5432/db").unwrap();
            let s = inject_credentials(&e, "t", "").unwrap();
            assert!(s.starts_with("postgresql://t@host"), "bare colon: {s}");
        }

        /// A password with characters that have a meaning in a URL must not
        /// break the authority part. It must decode back to the same password.
        #[test]
        fn special_characters_in_password_survive_round_trip() {
            let e = endpoint_of("postgresql://a:b@host:5432/db").unwrap();
            let s = inject_credentials(&e, "t", "p@ss:w/rd").unwrap();

            let parsed = url::Url::parse(&s).unwrap();
            assert_eq!(parsed.host_str(), Some("host"), "authority corrupted: {s}");
            assert_eq!(parsed.port(), Some(5432), "port corrupted: {s}");
            assert_eq!(parsed.username(), "t", "username corrupted: {s}");

            // The raw password must be escaped, not verbatim — a literal `@`
            // or `/` here is exactly what would split the authority wrongly.
            let raw = parsed.password().unwrap();
            assert!(
                !raw.contains('@') && !raw.contains('/'),
                "password not escaped: {raw}"
            );
        }

        /// SQLite has no user credentials, so there is nothing to give. The
        /// endpoint is `None`, and the caller gets `None`, not a guess.
        #[test]
        fn a_missing_endpoint_yields_none() {
            assert!(endpoint_of("not a url").is_none());
        }
    }

    // CLOACINA-T-0649: build_postgres_url must respect an explicit database name
    // in the URL and only fall back to the parameter when the URL has none.
    #[test]
    fn build_postgres_url_respects_explicit_dbname() {
        // Explicit dbname in the URL is preserved (NOT overridden by the param).
        let url =
            Database::build_postgres_url("postgres://u:p@host:5432/mydb", "cloacina").unwrap();
        assert!(
            url.contains("/mydb") && !url.contains("/cloacina"),
            "explicit dbname must win: {url}"
        );
    }

    // CLOACINA-T-0910: gssencmode=disable is defaulted (skips libpq's krb5/getenv
    // path — the getenv/setenv segfault race), but an explicit value wins.
    #[test]
    fn build_postgres_url_defaults_gssencmode_disable() {
        let url =
            Database::build_postgres_url("postgres://u:p@host:5432/mydb", "cloacina").unwrap();
        assert!(
            url.contains("gssencmode=disable"),
            "gssencmode=disable should be defaulted: {url}"
        );
        // Appends correctly when a query string already exists.
        let url2 = Database::build_postgres_url(
            "postgres://u:p@host:5432/mydb?sslmode=require",
            "cloacina",
        )
        .unwrap();
        assert!(
            url2.contains("sslmode=require") && url2.contains("gssencmode=disable"),
            "should append to existing query: {url2}"
        );
    }

    #[test]
    fn build_postgres_url_respects_explicit_gssencmode() {
        let url = Database::build_postgres_url(
            "postgres://u:p@host:5432/mydb?gssencmode=prefer",
            "cloacina",
        )
        .unwrap();
        assert!(
            url.contains("gssencmode=prefer") && !url.contains("gssencmode=disable"),
            "explicit gssencmode must win: {url}"
        );
    }

    #[test]
    fn build_postgres_url_falls_back_when_no_dbname() {
        // No path → fall back to the parameter.
        let url = Database::build_postgres_url("postgres://u:p@host:5432", "cloacina").unwrap();
        assert!(
            url.contains("/cloacina"),
            "should fall back to param: {url}"
        );
        // Bare "/" path also counts as "no database".
        let url2 = Database::build_postgres_url("postgres://u:p@host:5432/", "cloacina").unwrap();
        assert!(
            url2.contains("/cloacina"),
            "bare slash should fall back: {url2}"
        );
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0582: strict-search-path flag toggle
    // -----------------------------------------------------------------------
    //
    // The flag is a process-wide AtomicBool; tests for it must not run in
    // parallel with anything else that reads `is_strict_search_path()`.
    // We don't have a serial-test gate here since this is the only writer
    // surface, but document the constraint for future maintainers.

    /// CLOACINA-T-1686: the error of a tenant schema that is not first in
    /// the search path names the schema and says that no query runs.
    #[cfg(feature = "postgres")]
    #[test]
    fn the_cause_of_a_missing_tenant_schema_names_the_schema() {
        let cause = schema_not_first_cause("acme", Some("public"));
        assert!(
            cause.contains("the schema 'acme' does not exist, or this role cannot use it"),
            "{cause}"
        );
        assert!(
            cause.contains("search_path mismatch: expected 'acme', got Some(\"public\")"),
            "{cause}"
        );
    }

    /// PostgreSQL folds a schema name with no quotes to lower case.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_schema_name_is_compared_in_lower_case() {
        assert_eq!(folded_schema_name("Tenant_A"), "tenant_a");
    }

    #[test]
    fn strict_search_path_set_round_trip() {
        let prev = is_strict_search_path();
        set_strict_search_path(true);
        assert!(is_strict_search_path());
        set_strict_search_path(false);
        assert!(!is_strict_search_path());
        set_strict_search_path(prev);
    }

    #[cfg(feature = "postgres")]
    #[test]
    fn search_path_pool_error_carries_tenant_and_cause() {
        let err = search_path_pool_error("tenant_acme", "SET failed: permission denied");
        // PoolError doesn't impl PartialEq; assert via the Display impl.
        let s = format!("{}", err);
        assert!(
            s.contains("tenant_acme"),
            "error should name the tenant: {s}"
        );
        assert!(
            s.contains("CLOACI-T-0582"),
            "error should be marked with the ticket id: {s}"
        );
        assert!(
            s.contains("permission denied"),
            "error should carry the underlying cause: {s}"
        );
    }

    #[test]
    fn test_postgres_url_parsing_scenarios() {
        // Test complete URL with credentials and port
        let mut url = Url::parse("postgres://postgres:postgres@localhost:5432").unwrap();
        url.set_path("test_db");
        assert_eq!(url.path(), "/test_db");
        assert_eq!(url.scheme(), "postgres");
        assert_eq!(url.host_str(), Some("localhost"));
        assert_eq!(url.port(), Some(5432));
        assert_eq!(url.username(), "postgres");
        assert_eq!(url.password(), Some("postgres"));

        // Test URL without port
        let mut url = Url::parse("postgres://postgres:postgres@localhost").unwrap();
        url.set_path("test_db");
        assert_eq!(url.port(), None);

        // Test URL without credentials
        let mut url = Url::parse("postgres://localhost:5432").unwrap();
        url.set_path("test_db");
        assert_eq!(url.username(), "");
        assert_eq!(url.password(), None);

        // Test invalid URL
        assert!(Url::parse("not-a-url").is_err());
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn test_sqlite_connection_strings_passthrough() {
        // Plain file paths pass through unchanged + no tempfile owner.
        let (url, owner) = Database::materialize_sqlite_connection("/path/to/database.db").unwrap();
        assert_eq!(url, "/path/to/database.db");
        assert!(owner.is_none());

        let (url, owner) = Database::materialize_sqlite_connection("./database.db").unwrap();
        assert_eq!(url, "./database.db");
        assert!(owner.is_none());

        // sqlite:// prefix is stripped.
        let (url, owner) =
            Database::materialize_sqlite_connection("sqlite:///path/to/db.sqlite").unwrap();
        assert_eq!(url, "/path/to/db.sqlite");
        assert!(owner.is_none());

        // Query params after the sqlite:// scheme are dropped — they were
        // never interpreted, and must not leak into the filename
        // (CLOACINA-T-0912).
        let (url, owner) =
            Database::materialize_sqlite_connection("sqlite://app.db?mode=rwc&_journal_mode=WAL")
                .unwrap();
        assert_eq!(url, "app.db");
        assert!(owner.is_none());

        // ...but a bare path keeps its bytes (no scheme, no query semantics).
        let (url, _) = Database::materialize_sqlite_connection("weird?name.db").unwrap();
        assert_eq!(url, "weird?name.db");

        // `sqlite://:memory:?cache=shared` still hits the tempfile path.
        let (url, owner) =
            Database::materialize_sqlite_connection("sqlite://:memory:?cache=shared").unwrap();
        assert_ne!(url, ":memory:");
        assert!(owner.is_some());
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn test_sqlite_memory_substitutes_tempfile() {
        // `:memory:` (with or without prefix) becomes a path in a temporary
        // folder, and the TempDir owner is returned so the caller can keep
        // the folder alive for the Database's lifetime.
        for input in [":memory:", "sqlite://:memory:"] {
            let (url, owner) = Database::materialize_sqlite_connection(input).unwrap();
            assert_ne!(url, ":memory:", "input '{}' was not substituted", input);
            let owner =
                owner.unwrap_or_else(|| panic!("input '{}' returned no tempfile owner", input));
            let folder = owner.path().to_path_buf();
            assert_eq!(std::path::Path::new(&url).parent(), Some(folder.as_path()));
            assert!(folder.exists(), "no folder for '{url}' of input '{input}'");
            // Drop the owner: the folder should disappear.
            drop(owner);
            assert!(!folder.exists(), "the folder of '{url}' is still there");
        }
    }

    /// CLOACINA-T-1206: a URL of no known backend is an error, not a panic.
    #[test]
    fn an_unknown_database_url_is_an_error_not_a_panic() {
        let result = Database::try_new_with_schema("mysql://x", "", 1, None);
        assert!(
            matches!(result, Err(DatabaseError::UnknownBackend { .. })),
            "{:?}",
            result.err()
        );
    }

    /// CLOACINA-T-1206: `from_url` gives the error; it names the scheme and
    /// never the rest of the URL.
    #[test]
    fn from_url_names_the_scheme_and_not_the_password() {
        let err = BackendType::from_url("mysql://x").unwrap_err();
        assert!(err.to_string().contains("mysql://"), "{err}");

        let err = BackendType::from_url("mysql://robin:s3cret@db.example/x").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("mysql://"), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
        assert!(!text.contains("robin"), "{text}");

        let err = BackendType::from_url("robin:s3cret@db.example").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("(none)"), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
    }

    #[test]
    fn test_backend_type_detection() {
        let detect = |url: &str| BackendType::from_url(url).expect(url);

        #[cfg(feature = "postgres")]
        {
            assert_eq!(detect("postgres://localhost/db"), BackendType::Postgres);
            assert_eq!(detect("postgresql://localhost/db"), BackendType::Postgres);
        }

        #[cfg(feature = "sqlite")]
        {
            assert_eq!(detect("sqlite:///path/to/db"), BackendType::Sqlite);
            assert_eq!(detect("/absolute/path.db"), BackendType::Sqlite);
            assert_eq!(detect("./relative/path.db"), BackendType::Sqlite);
            assert_eq!(detect(":memory:"), BackendType::Sqlite);
            assert_eq!(detect("database.sqlite"), BackendType::Sqlite);
            assert_eq!(detect("database.sqlite3"), BackendType::Sqlite);
            // SQLite URI format with mode and cache options
            assert_eq!(
                detect("file:test?mode=memory&cache=shared"),
                BackendType::Sqlite
            );
            assert_eq!(
                detect("file:cloacina_test?mode=memory&cache=shared"),
                BackendType::Sqlite
            );
        }
    }
}
