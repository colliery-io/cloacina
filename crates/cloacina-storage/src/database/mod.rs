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

//! # Database Layer
//!
//! This module gives the database connection, the schema and the migrations.
//! Cloacina uses them to store the context and the metadata of each execution.
//!
//! ## Components
//!
//! - [`connection`]: Database connection management and pooling
//! - [`schema`]: Diesel schema definitions
//! - `admin`: Tenant schemas, users and roles (PostgreSQL only)
//! - [`migration_lock`]: Migrations under a database lock (PostgreSQL)
//! - [`schema_release`]: The release row of each schema and its guards
//! - [`universal_types`]: Wrapper types for both backends
//!
//! ## Database Support
//!
//! Compile-time feature flags select PostgreSQL, SQLite or both:
//! - PostgreSQL: native UUID and timestamp types
//! - SQLite: a file or an in-memory database, with type conversions
//!
//! The database layer does these things:
//! - It stores and reads the context.
//! - It records the state of each task execution.
//! - It runs the schema migrations automatically.
//!
//! ## Connection Pooling
//!
//! The module uses `deadpool-diesel` for the connection pool:
//! - PostgreSQL pool size: the `max_size` that the caller gives
//! - SQLite pool size: always 4
//! - Longest wait for a connection: 30 seconds
//!
//! ## Error Handling
//!
//! The module gives a `Result` type alias for results with a
//! `diesel::result::Error`. Other operations have their own error types,
//! for example [`connection::DatabaseError`] and `admin::AdminError`.
//!
//! ## Migration System
//!
//! The migration system uses the migration framework of Diesel. It has:
//! - Automatic detection and run of pending migrations
//! - Version records in the database (`__diesel_schema_migrations`)
//! - A `down.sql` next to each `up.sql`
//! - PostgreSQL migrations that run in one transaction under a lock
//!
//! The migrations are in `src/database/migrations/postgres` and
//! `src/database/migrations/sqlite`. The build embeds them into the binary.
//!
//! ## Usage
//!
//! ```rust,ignore
//! use cloacina::database::Database;
//! use cloacina::runner::DefaultRunner;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Initialize executor (automatically runs migrations)
//! let executor = DefaultRunner::new("postgresql://user:pass@localhost/cloacina").await?;
//!
//! // Manual database access example: a pool of 15 connections
//! let database = Database::new("postgresql://user:pass@localhost", "cloacina", 15);
//!
//! // Run migrations manually if needed
//! database.run_migrations().await?;
//!
//! // Get the connection pool
//! let pool = database.pool();
//! # Ok(())
//! # }
//! ```
//!
//! ## Public Types
//!
//! - `DbPool`: The connection pool type (builds with one backend only)
//! - [`Result<T>`]: The type alias for database operation results
//!
//! ## Public Functions
//!
//! - `run_migrations`: Runs the pending database migrations (builds with one backend only)
//!
//! `DefaultRunner` applies the migrations automatically. For access at a lower
//! level, call `run_migrations()` yourself.

#[cfg(feature = "postgres")]
pub mod admin;
pub mod connection;
#[cfg(all(test, feature = "sqlite"))]
mod migration_089_tests;
pub mod migration_lock;
// The Diesel table definitions have one item for each column, so the doc
// lint is off here (CLOACINA-T-1458 note n-2, CLOACINA-T-1635).
#[allow(missing_docs)]
pub mod schema;
pub mod schema_release;
#[cfg(feature = "test-support")]
mod test_database;
pub mod universal_types;

use diesel_migrations::{EmbeddedMigrations, embed_migrations};

// Re-export connection types from the connection module
pub use connection::{AnyConnection, AnyPool, BackendType, Database, WriteTransaction};
#[cfg(feature = "test-support")]
pub use test_database::{test_database, test_database_file};

// Legacy type aliases - only available when exactly one backend is enabled
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
pub use connection::{DbConnection, DbConnectionManager, DbPool};

#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
pub use connection::{DbConnection, DbPool};

// Re-export admin types for tenant management (PostgreSQL only)
#[cfg(feature = "postgres")]
pub use admin::{
    AdminError, BUILD_ROLE_GRANTS, BuildCredential, DatabaseAdmin, GLOBAL_LAYOUT_TABLE,
    GLOBAL_SCHEMA, GlobalSplit, OldRoleMember, SERVER_BOOKKEEPING_TABLES, SERVER_GLOBAL_TABLES,
    SERVER_ROLE_TABLES, SERVER_ROLE_VERBS, TenantConfig, TenantCredentials, build_role_name,
    open_tenant_database, server_role_name, validate_tenant_name,
};

/// The type alias for database operation results with a Diesel error.
pub type Result<T> = std::result::Result<T, diesel::result::Error>;

// Re-export universal types for convenience
pub use universal_types::{
    DbBinary, DbBool, DbTimestamp, DbUuid, UniversalBinary, UniversalBool, UniversalTimestamp,
    UniversalUuid,
};

/// The embedded migrations for PostgreSQL.
#[cfg(feature = "postgres")]
pub const POSTGRES_MIGRATIONS: EmbeddedMigrations =
    embed_migrations!("src/database/migrations/postgres");

/// The embedded migrations for SQLite.
#[cfg(feature = "sqlite")]
pub const SQLITE_MIGRATIONS: EmbeddedMigrations =
    embed_migrations!("src/database/migrations/sqlite");

/// The embedded migrations for automatic schema management.
///
/// It holds all SQL migration files that set up the database schema.
/// Note: In a build with both backends, use POSTGRES_MIGRATIONS or
/// SQLITE_MIGRATIONS for your backend. This alias is PostgreSQL by default.
#[cfg(feature = "postgres")]
pub const MIGRATIONS: EmbeddedMigrations = POSTGRES_MIGRATIONS;

/// The embedded migrations alias (SQLite without the `postgres` feature).
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
pub const MIGRATIONS: EmbeddedMigrations = SQLITE_MIGRATIONS;

/// Runs the pending database migrations.
///
/// This function applies each pending migration, so the database schema
/// agrees with this release. PostgreSQL migrations run under the migration
/// lock. SQLite migrations run with the release guard.
///
/// Note: This function is only available with exactly one database backend
/// (postgres or sqlite, not both). In a build with both backends, use
/// `run_migrations_postgres` or `run_migrations_sqlite`.
///
/// # Arguments
///
/// * `conn` - A mutable reference to a database connection (PostgreSQL or SQLite)
///
/// # Returns
///
/// * `Ok(())` - When the migrations complete
///
/// # Panics
///
/// When a migration fails, or when the release guard refuses the schema.
///
/// # Errors
///
/// This function does not return an error. It panics on a failure, as `# Panics` says.
///
/// # Examples
///
/// ```rust,ignore
/// use cloacina::database::{run_migrations, DbConnection};
///
/// # fn example(mut conn: DbConnection) -> Result<(), diesel::result::Error> {
/// run_migrations(&mut conn)?;
/// # Ok(())
/// # }
/// ```
#[cfg(any(
    all(feature = "postgres", not(feature = "sqlite")),
    all(feature = "sqlite", not(feature = "postgres"))
))]
#[cfg(feature = "test-support")]
pub fn run_migrations(conn: &mut DbConnection) -> Result<()> {
    // PostgreSQL: under the migration lock (CLOACINA-T-1042).
    #[cfg(feature = "postgres")]
    migration_lock::run_pending_postgres_migrations_locked(conn).expect("Failed to run migrations");
    // SQLite: with the release guard (CLOACINA-T-1087).
    #[cfg(not(feature = "postgres"))]
    schema_release::run_pending_sqlite_migrations_guarded(conn).expect("Failed to run migrations");
    Ok(())
}

/// Runs the pending PostgreSQL database migrations, under the migration lock.
///
/// This function applies each pending migration, so the PostgreSQL schema
/// agrees with this release. Use this function in a build with both
/// backends, where `run_migrations` is not available.
///
/// # Arguments
///
/// * `conn` - A mutable reference to a PostgreSQL database connection
///
/// # Returns
///
/// * `Ok(())` - When the migrations complete
///
/// # Panics
///
/// When a migration fails, or when the release guard refuses the schema.
///
/// # Errors
///
/// This function does not return an error. It panics on a failure, as `# Panics` says.
#[cfg(feature = "postgres")]
#[cfg(feature = "test-support")]
pub fn run_migrations_postgres(conn: &mut diesel::pg::PgConnection) -> Result<()> {
    // Under the migration lock, so two processes that start together do not
    // race (CLOACINA-T-1042). See [`migration_lock`].
    migration_lock::run_pending_postgres_migrations_locked(conn)
        .expect("Failed to run PostgreSQL migrations");
    Ok(())
}

/// Runs the pending SQLite database migrations, with the release guard.
///
/// This function applies each pending migration, so the SQLite schema agrees
/// with this release. Use this function in a build with both backends, where
/// `run_migrations` is not available.
///
/// # Arguments
///
/// * `conn` - A mutable reference to a SQLite database connection
///
/// # Returns
///
/// * `Ok(())` - When the migrations complete
///
/// # Panics
///
/// When a migration fails, or when the release guard refuses the schema.
///
/// # Errors
///
/// This function does not return an error. It panics on a failure, as `# Panics` says.
#[cfg(feature = "sqlite")]
#[cfg(feature = "test-support")]
pub fn run_migrations_sqlite(conn: &mut diesel::sqlite::SqliteConnection) -> Result<()> {
    // With the release guard (CLOACINA-T-1087).
    schema_release::run_pending_sqlite_migrations_guarded(conn)
        .expect("Failed to run SQLite migrations");
    Ok(())
}
