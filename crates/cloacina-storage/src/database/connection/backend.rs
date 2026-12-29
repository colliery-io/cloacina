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

//! Database backend types and runtime backend selection.

use super::DatabaseError;

// Conditional imports based on enabled features
#[cfg(feature = "postgres")]
use deadpool_diesel::postgres::{Manager as PgManager, Pool as PgPool};
#[cfg(feature = "postgres")]
use diesel::PgConnection;

#[cfg(feature = "sqlite")]
use deadpool_diesel::sqlite::Pool as SqlitePool;
#[cfg(feature = "sqlite")]
use diesel::SqliteConnection;

// =============================================================================
// Runtime Database Backend Selection
// =============================================================================

/// Represents the database backend type, detected at runtime from the connection URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendType {
    /// PostgreSQL backend
    #[cfg(feature = "postgres")]
    Postgres,
    /// SQLite backend
    #[cfg(feature = "sqlite")]
    Sqlite,
}

impl BackendType {
    /// Detect the backend type from a connection URL.
    ///
    /// # Arguments
    /// * `url` - The database connection URL
    ///
    /// # Returns
    /// The detected `BackendType`
    ///
    /// # Errors
    /// [`DatabaseError::UnknownBackend`] if the URL matches no enabled
    /// backend (CLOACINA-T-1206). The error names the scheme of the URL, not
    /// the URL, so a password in the URL does not reach a log.
    #[allow(unused_variables)]
    pub fn from_url(url: &str) -> Result<Self, DatabaseError> {
        #[cfg(feature = "postgres")]
        if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            return Ok(BackendType::Postgres);
        }

        // SQLite URLs can be:
        // - sqlite:// prefix
        // - file: URI format (e.g., file:test?mode=memory&cache=shared)
        // - file paths (relative or absolute)
        // - :memory: for in-memory databases
        #[cfg(feature = "sqlite")]
        if url.starts_with("sqlite://")
            || url.starts_with("file:")
            || url.starts_with("/")
            || url.starts_with("./")
            || url.starts_with("../")
            || url == ":memory:"
            || url.ends_with(".db")
            || url.ends_with(".sqlite")
            || url.ends_with(".sqlite3")
        {
            return Ok(BackendType::Sqlite);
        }

        #[cfg(all(feature = "postgres", feature = "sqlite"))]
        let expected = "postgres://, postgresql://, sqlite://, file:, a file path or :memory:";
        #[cfg(all(feature = "postgres", not(feature = "sqlite")))]
        let expected = "postgres:// or postgresql:// (this build has no sqlite backend)";
        #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
        let expected =
            "sqlite://, file:, a file path or :memory: (this build has no postgres backend)";
        #[cfg(not(any(feature = "postgres", feature = "sqlite")))]
        let expected = "nothing: this build has no database backend";

        Err(DatabaseError::UnknownBackend {
            scheme: url_scheme(url),
            expected,
        })
    }
}

/// The scheme of a URL for an error message: the text before `://`, or
/// `(none)`. Never the rest of the URL, which can hold a password.
fn url_scheme(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, _)) if !scheme.is_empty() && !scheme.contains(['@', ':', '/']) => {
            format!("{scheme}://")
        }
        _ => "(none)".to_string(),
    }
}

// =============================================================================
// AnyConnection - Multi-backend connection type
// =============================================================================
// When both backends are enabled, use an enum with MultiConnection derive.
// When only one backend is enabled, use a type alias for simpler code.

/// A connection enum that wraps a PostgreSQL or a SQLite connection.
///
/// This enum uses the `MultiConnection` derive macro of Diesel to select the
/// database backend at runtime. The connection URL sets the connection type.
#[cfg(all(feature = "postgres", feature = "sqlite"))]
#[derive(diesel::MultiConnection)]
pub enum AnyConnection {
    /// PostgreSQL connection variant
    Postgres(PgConnection),
    /// SQLite connection variant
    Sqlite(SqliteConnection),
}

/// With only the `postgres` feature, AnyConnection is a PgConnection.
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
pub type AnyConnection = PgConnection;

/// With only the `sqlite` feature, AnyConnection is a SqliteConnection.
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
pub type AnyConnection = SqliteConnection;

// =============================================================================
// AnyPool - Multi-backend connection pool type
// =============================================================================
// When both backends are enabled, use an enum.
// When only one backend is enabled, use a type alias.

/// A pool enum that wraps a PostgreSQL or a SQLite connection pool.
///
/// This enum selects the pool at runtime from the detected backend.
#[cfg(all(feature = "postgres", feature = "sqlite"))]
#[derive(Clone)]
pub enum AnyPool {
    /// PostgreSQL connection pool
    Postgres(PgPool),
    /// SQLite connection pool
    Sqlite(SqlitePool),
}

#[cfg(all(feature = "postgres", feature = "sqlite"))]
impl std::fmt::Debug for AnyPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AnyPool::Postgres(_) => write!(f, "AnyPool::Postgres(...)"),
            AnyPool::Sqlite(_) => write!(f, "AnyPool::Sqlite(...)"),
        }
    }
}

#[cfg(all(feature = "postgres", feature = "sqlite"))]
impl AnyPool {
    /// Closes the connection pool and releases all connections.
    ///
    /// After this call, each request for a connection from the pool fails
    /// at once. This includes the requests that wait now.
    pub fn close(&self) {
        match self {
            AnyPool::Postgres(pool) => pool.close(),
            AnyPool::Sqlite(pool) => pool.close(),
        }
    }
}

/// With only the `postgres` feature, AnyPool is a PgPool.
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
pub type AnyPool = PgPool;

/// With only the `sqlite` feature, AnyPool is a SqlitePool.
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
pub type AnyPool = SqlitePool;

// =============================================================================
// Legacy Type Aliases (for backward compatibility during migration)
// =============================================================================
// Note: With dual-backend support, use AnyConnection and AnyPool instead.
// These aliases default to PostgreSQL for backwards compatibility.

/// The type alias for the connection type (PostgreSQL by default).
#[cfg(feature = "postgres")]
pub type DbConnection = PgConnection;

/// The type alias for the connection type (SQLite without the `postgres` feature).
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
pub type DbConnection = SqliteConnection;

/// The type alias for the connection manager (PostgreSQL by default).
#[cfg(feature = "postgres")]
pub type DbConnectionManager = PgManager;

/// The type alias for the connection pool (PostgreSQL by default).
#[cfg(feature = "postgres")]
pub type DbPool = PgPool;

/// The type alias for the connection pool (SQLite without the `postgres` feature).
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
pub type DbPool = SqlitePool;

// =============================================================================
// Backend Dispatch Macro
// =============================================================================
// This macro handles conditional compilation for backend dispatch patterns.
// When both backends are enabled, it uses a match statement.
// When only one backend is enabled, it compiles only that branch.

/// Selects the code of one backend from the compile-time features.
///
/// Usage:
/// ```ignore
/// dispatch_backend!(
///     backend_type_expr,
///     postgres_expr,
///     sqlite_expr
/// )
/// ```
///
/// With both the `postgres` and the `sqlite` feature, the macro expands to a match statement.
/// With only one feature, the macro compiles only the branch of that backend.
#[macro_export]
macro_rules! dispatch_backend {
    ($backend:expr_2021, $pg_branch:expr_2021, $sqlite_branch:expr_2021) => {{
        // Both backends enabled: use match
        #[cfg(all(feature = "postgres", feature = "sqlite"))]
        {
            match $backend {
                $crate::database::BackendType::Postgres => $pg_branch,
                $crate::database::BackendType::Sqlite => $sqlite_branch,
            }
        }

        // Only postgres enabled: directly use postgres branch
        #[cfg(all(feature = "postgres", not(feature = "sqlite")))]
        {
            let _ = $backend; // suppress unused warning
            $pg_branch
        }

        // Only sqlite enabled: directly use sqlite branch
        #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
        {
            let _ = $backend; // suppress unused warning
            $sqlite_branch
        }
    }};
}

// =============================================================================
// WriteTransaction — the one way to open a transaction that writes
// =============================================================================

/// Opens a transaction that writes (CLOACINA-T-1705). Each query body of the
/// crates that writes in a transaction uses it.
///
/// - PostgreSQL: a plain transaction.
/// - SQLite: an immediate transaction. It takes the write lock at its start,
///   and waits for another writer as long as `busy_timeout` says.
///
/// On SQLite, a plain transaction that reads first holds a snapshot. When
/// another connection commits after that read, the first write of the
/// transaction fails at once with "database is locked". `busy_timeout` does
/// not help there: a wait cannot make the snapshot current.
///
/// Clippy refuses a direct call of `Connection::transaction` (`clippy.toml`).
/// Do not nest it: SQLite has no immediate transaction in a transaction.
pub trait WriteTransaction: diesel::connection::Connection {
    /// Runs `body` in one transaction. The transaction commits when `body`
    /// gives `Ok`, and rolls back when it gives `Err`.
    ///
    /// # Errors
    ///
    /// Returns the error of `body`.
    /// Also returns an error when the transaction does not start or does not commit.
    fn write_transaction<T, E, F>(&mut self, body: F) -> Result<T, E>
    where
        F: FnOnce(&mut Self) -> Result<T, E>,
        E: From<diesel::result::Error>;
}

#[cfg(feature = "postgres")]
impl WriteTransaction for diesel::PgConnection {
    #[allow(clippy::disallowed_methods)] // This is the helper.
    fn write_transaction<T, E, F>(&mut self, body: F) -> Result<T, E>
    where
        F: FnOnce(&mut Self) -> Result<T, E>,
        E: From<diesel::result::Error>,
    {
        diesel::connection::Connection::transaction(self, body)
    }
}

#[cfg(feature = "sqlite")]
impl WriteTransaction for diesel::SqliteConnection {
    fn write_transaction<T, E, F>(&mut self, body: F) -> Result<T, E>
    where
        F: FnOnce(&mut Self) -> Result<T, E>,
        E: From<diesel::result::Error>,
    {
        self.immediate_transaction(body)
    }
}

// =============================================================================
// interact_on_backend! — write the Diesel query body ONCE (COLLIERY-I-0134)
// =============================================================================
// The DAL grabs CONCRETE pooled connections from two separate deadpool pools:
// `get_postgres_connection() -> Object<PgManager>` hands the closure a
// `&mut PgConnection`; `get_sqlite_connection() -> Object<SqliteManager>` hands
// it a `&mut SqliteConnection`. That concrete-type divergence is the only reason
// ~330 byte-identical `*_postgres`/`*_sqlite` twin methods exist. This macro
// authors the Diesel closure body a single time and expands it (via
// `dispatch_backend!`) into a postgres arm and a sqlite arm — each monomorphized
// against its concrete connection type. Under single-feature builds only the
// live arm compiles (cfg); under dual-feature both arms are emitted and the same
// `move` closure appears in each. That is sound: they are mutually-exclusive
// `match` arms, so only one ever runs, and Rust permits moving the same captured
// variable in different arms of one `match`.

/// Runs a Diesel closure on the backend of `$dal`. You write the query body
/// only once.
///
/// The macro expands to `dispatch_backend!($dal.backend(), <pg arm>, <sqlite arm>)`.
/// Each arm checks out its pooled connection and runs
/// `conn.interact(move |conn| <body>)`.
///
/// # Return type & error contract
///
/// The macro gives `Result<R, diesel::result::Error>` and does the `.await`
/// itself. Do NOT add `.await` at the call site. The macro puts the two
/// failures that are not Diesel errors into
/// `diesel::result::Error::QueryBuilderError`. These are the `deadpool`
/// checkout errors and `deadpool_diesel::InteractError`. Thus the call site
/// maps exactly ONE `diesel::result::Error` to its domain error, with one
/// `.map_err(|e| …)?` closure. That closure can also test
/// `matches!(e, diesel::result::Error::NotFound)`.
///
/// A real `diesel::result::Error::NotFound` or a UNIQUE (duplicate) violation
/// is the *inner* Diesel error. It goes through UNCHANGED, so the call site
/// can still detect it.
///
/// # Usage
/// ```ignore
/// let key: UnifiedSigningKey = interact_on_backend!(self.dal, |conn| {
///     signing_keys::table
///         .filter(signing_keys::id.eq(key_id))
///         .first(conn)
/// })
/// .map_err(|e| {
///     if matches!(e, diesel::result::Error::NotFound) {
///         KeyError::NotFound(key_id)
///     } else {
///         KeyError::Database(e.to_string())
///     }
/// })?;
/// ```
#[macro_export]
macro_rules! interact_on_backend {
    ($dal:expr_2021, |$conn:ident| $body:expr_2021) => {{
        $crate::dispatch_backend!(
            $dal.backend(),
            {
                async {
                    let __conn = $dal
                        .database
                        .get_postgres_connection()
                        .await
                        .map_err(|__e| {
                            ::diesel::result::Error::QueryBuilderError(__e.to_string().into())
                        })?;
                    __conn.interact(move |$conn| $body).await.map_err(|__e| {
                        ::diesel::result::Error::QueryBuilderError(__e.to_string().into())
                    })?
                }
                .await
            },
            {
                async {
                    let __conn = $dal.database.get_sqlite_connection().await.map_err(|__e| {
                        ::diesel::result::Error::QueryBuilderError(__e.to_string().into())
                    })?;
                    __conn.interact(move |$conn| $body).await.map_err(|__e| {
                        ::diesel::result::Error::QueryBuilderError(__e.to_string().into())
                    })?
                }
                .await
            }
        )
    }};
}
