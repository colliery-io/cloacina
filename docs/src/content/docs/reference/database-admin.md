---
title: "DatabaseAdmin API Reference"
description: "API documentation for per-tenant database credential management"
sidebar:
  order: 20
---

The `DatabaseAdmin` module provides utilities for creating and managing per-tenant database users and schemas in PostgreSQL multi-tenant deployments.

## Overview

```rust
use cloacina::database::{Database, DatabaseAdmin, TenantConfig, TenantCredentials};
```

## Types

### DatabaseAdmin

Administrative interface for tenant provisioning operations.

```rust
pub struct DatabaseAdmin {
    // Private fields
}

impl DatabaseAdmin {
    /// Create a new database administrator
    pub fn new(database: Database) -> Self;

    /// Create a complete tenant setup (schema + user + permissions + migrations)
    pub fn create_tenant(&self, tenant_config: TenantConfig) -> Result<TenantCredentials, AdminError>;

    /// Remove a tenant (user + schema)
    pub fn remove_tenant(&self, schema_name: &str, username: &str) -> Result<(), AdminError>;

    /// The tenant schemas that hold migrations: each non-system schema
    /// with a `__diesel_schema_migrations` table
    pub async fn list_migrated_tenant_schemas(&self) -> Result<Vec<String>, AdminError>;

    /// Run the pending migrations of one tenant schema, in one transaction
    /// under the migration lock. Returns how many ran
    pub async fn migrate_tenant_schema(&self, schema_name: &str) -> Result<usize, AdminError>;

    /// Whether the schema has a `__diesel_schema_migrations` table
    pub async fn is_migrated_tenant_schema(&self, schema_name: &str) -> Result<bool, AdminError>;
}
```

The API server calls `list_migrated_tenant_schemas` and
`migrate_tenant_schema` at each start: it migrates the `public` schema and
then each tenant schema. Each replica also calls
`is_migrated_tenant_schema` and `migrate_tenant_schema` when it first opens
a tenant. See
[Upgrading the server](../../how-to/service/production-deployment/#upgrading-the-server).

### TenantConfig

Configuration for creating a new tenant.

```rust
pub struct TenantConfig {
    /// Schema name for the tenant (e.g., "tenant_acme")
    pub schema_name: String,

    /// Username for the tenant's database user (e.g., "acme_user")
    pub username: String,

    /// Password for the tenant user - empty string triggers auto-generation
    pub password: String,
}
```

### TenantCredentials

Credentials returned after tenant creation.

```rust
pub struct TenantCredentials {
    /// Username of the created tenant user
    pub username: String,

    /// Password (either provided or auto-generated)
    pub password: String,

    /// Schema name for the tenant
    pub schema_name: String,

    /// Ready-to-use connection string for the tenant
    pub connection_string: String,
}
```

### AdminError

Errors that can occur during database administration operations.

```rust
#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),

    #[error("Connection pool error: {0}")]
    Pool(#[from] diesel::r2d2::PoolError),

    #[error("SQL execution error: {message}")]
    SqlExecution { message: String },

    #[error("Invalid configuration: {message}")]
    InvalidConfig { message: String },
}
```

## Examples

### Basic Tenant Creation

```rust
use cloacina::database::{Database, DatabaseAdmin, TenantConfig};

// Create admin connection
let admin_db = Database::new(
    "postgresql://admin:admin_pass@localhost/cloacina",
    "cloacina",
    10
);
let admin = DatabaseAdmin::new(admin_db);

// Create tenant with auto-generated password
let creds = admin.create_tenant(TenantConfig {
    schema_name: "tenant_acme".to_string(),
    username: "acme_user".to_string(),
    password: "".to_string(), // Empty = auto-generate
})?;

println!("Created tenant:");
println!("  Username: {}", creds.username);
println!("  Password: {}", creds.password);
println!("  Connection: {}", creds.connection_string);
```

### Custom Password

```rust
// Create tenant with custom password
let creds = admin.create_tenant(TenantConfig {
    schema_name: "tenant_xyz".to_string(),
    username: "xyz_user".to_string(),
    password: "custom_secure_password".to_string(),
})?;
```

### Remove Tenant

```rust
// Remove tenant and all associated data
admin.remove_tenant("tenant_xyz", "xyz_user")?;
```

## Password Security

### Auto-Generated Passwords

When `password` is an empty string, a cryptographically secure password is generated:

- **Length**: 32 characters
- **Character Set**: 62 characters — uppercase, lowercase, and digits only (symbols are excluded to avoid URL/connection-string escaping issues)
- **Entropy**: ~190 bits
- **Generator**: Uses `rand::rng()` (a CSPRNG seeded from the OS) for cryptographic randomness

### Password Handling

1. **No Storage**: Cloacina never stores passwords
2. **PostgreSQL Hashing**: All passwords are hashed with SCRAM-SHA-256 by PostgreSQL
3. **Immediate Return**: Credentials are returned to the admin for secure distribution
4. **One-Time View**: The plaintext password is only available at creation time

## Database Operations

### What `create_tenant` Does

The method performs these operations in a single transaction:

1. **Create Schema**
   ```sql
   CREATE SCHEMA IF NOT EXISTS tenant_xyz
   ```

2. **Create User**
   ```sql
   CREATE USER xyz_user WITH PASSWORD '...'
   ```

3. **Grant Permissions**
   ```sql
   GRANT USAGE ON SCHEMA tenant_xyz TO xyz_user;
   GRANT CREATE ON SCHEMA tenant_xyz TO xyz_user;
   GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA tenant_xyz TO xyz_user;
   GRANT ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA tenant_xyz TO xyz_user;
   ALTER DEFAULT PRIVILEGES IN SCHEMA tenant_xyz GRANT ALL ON TABLES TO xyz_user;
   ALTER DEFAULT PRIVILEGES IN SCHEMA tenant_xyz GRANT ALL ON SEQUENCES TO xyz_user;
   ```

4. **Run Migrations**
   - Sets search_path to the tenant schema
   - Executes all Cloacina migrations in that schema

5. **Make the Build Role** (CLOACINA-T-1063)
   - `CREATE ROLE "tenant_xyz$build" LOGIN NOINHERIT`, with no password
   - Grants on the tenant's build tables only:
   ```sql
   GRANT USAGE ON SCHEMA tenant_xyz TO "tenant_xyz$build";
   GRANT SELECT, UPDATE ON tenant_xyz.workflow_packages TO "tenant_xyz$build";
   GRANT SELECT ON tenant_xyz.workflow_registry TO "tenant_xyz$build";
   GRANT SELECT, INSERT, DELETE ON tenant_xyz.package_providers TO "tenant_xyz$build";
   GRANT SELECT, INSERT, DELETE ON tenant_xyz.package_artifacts TO "tenant_xyz$build";
   ```
   The name is `build_role_name(schema)`: the schema name, lower case, with
   `$build`. `migrate_tenant_schema` gives the grants again after each
   migration run, and makes the role if it is absent; `ensure_build_role`
   does the same for `public` (`public$build`). Both run under the migration
   lock. `issue_build_password(schema)` sets a new random password and gives
   it back; the server calls it each time it starts the tenant's compiler and
   writes the password only into that compiler's URL.

6. **Make the Server Role** (CLOACINA-T-1080)
   - `CREATE ROLE "tenant_xyz$server" NOLOGIN NOINHERIT`: no password, no login
   - `GRANT USAGE ON SCHEMA tenant_xyz`, then
     `GRANT SELECT, INSERT, UPDATE, DELETE` on each table of
     `SERVER_ROLE_TABLES` in the tenant schema, and `USAGE` on the sequences
     of those tables. No `CREATE`, no default privileges, and no grant on a
     table of `SERVER_GLOBAL_TABLES` (keys, accounts, sessions, tickets,
     audit rows, pools, limits, agents, the result inbox, signing and trusted
     keys) or of `SERVER_BOOKKEEPING_TABLES` (the migration table and the
     release row).
   - The connected user becomes a member that may take the role:
     `GRANT "tenant_xyz$server" TO CURRENT_USER WITH INHERIT FALSE, SET TRUE`
     (Postgres 16 and later; a plain `GRANT` before 16).
   The name is `server_role_name(schema)`: the schema name, lower case, with
   `$server`. `migrate_tenant_schema` gives the grants again after each
   migration run, and makes the role if it is absent, so a tenant made by an
   older version gets it at the next server start. `ensure_server_role(schema)`
   does the same on its own. The server's pool of the tenant connects as the
   admin user and runs `SET ROLE "tenant_xyz$server"` at each checkout
   (`Database::with_session_role`). The server makes `public$server` at
   start, after the move of the global tables below.

### The global schema (server only)

`split_global_schema()` moves the global tables (`SERVER_GLOBAL_TABLES`)
from `public` into the schema `cloacina_global` (`GLOBAL_SCHEMA`), in one
transaction under the migration lock. The server runs it at each start,
after the migrations of `public`; a start with nothing to move changes
nothing. It also makes `cloacina_global.delivery_outbox` once and moves to
it every row of `public.delivery_outbox` that is not a run-finished notice
(`recipient = 'alert_webhook'`). The mark `cloacina_global.cloacina_global_layout`
(`id = 1`, `written_by`, `moved_at`) records the release; it is read with the
release check of each schema: more than one minor ahead stops the start, one
minor ahead changes nothing. A schema `cloacina_global` that holds migrations
(a tenant of that name) stops it, and `create_tenant` refuses the name.
`migrate_public_schema()` runs the migrations of `public` with the search
path `public, cloacina_global`. Embedded use does not call either: its
tables stay where its migrations made them.

The migrations of `public` change `public.delivery_outbox` only, not
`cloacina_global.delivery_outbox`. So a Postgres migration that changes
`delivery_outbox` also changes `cloacina_global.delivery_outbox`, guarded
with `IF EXISTS`, since a fresh database and embedded use have no such
table:

```sql
ALTER TABLE delivery_outbox ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE IF EXISTS cloacina_global.delivery_outbox
    ADD COLUMN IF NOT EXISTS attempts INTEGER NOT NULL DEFAULT 0;
```

The second statement runs in each schema's migration run, so it is written
to run more than once. At each start, after the move, `split_global_schema()`
compares the columns of the two tables (name, type, nullability; not
defaults). A difference stops the start with an error that names both tables
and each column that differs.

### What `remove_tenant` Does

The method performs these operations in a single transaction, with each lock
wait bounded to 5 s (`REMOVE_LOCK_TIMEOUT`):

1. **Delete the tenant's admin-schema rows** (`TENANT_ROWS`, `TENANT_FLEET_ROWS`): its API keys and their sessions, WebSocket tickets, local accounts, delivery outbox and reactor rows, agent limit, desired count, pools and agent rows, and the trusted keys, signing keys, package signatures, trust grants and secrets of its org. The tenant is `schema_name`. A table the admin schema does not have is skipped. Audit rows stay.
2. **Write one `tenant.removed` audit row**, while the schema exists.
3. **Drop Schema**: `DROP SCHEMA IF EXISTS tenant_xyz CASCADE`
4. **Drop User**: `DROP USER IF EXISTS xyz_user` (the user may have another name than the schema)
5. **Drop the Build Role and the Server Role**: `DROP ROLE IF EXISTS
   "tenant_xyz$build"`, `DROP ROLE IF EXISTS "tenant_xyz$server"`; their
   grants went with the schema

A failure rolls everything back and returns the error; a second call finishes
the removal. A call for a tenant that is gone returns `Ok`.
> **Production callers: use the HTTP route, not this library call.**
> Per CLOACI-T-0581 and CLOACINA-T-1095, the server's `DELETE /v1/tenants/{name}` route
> performs an orchestrated teardown around this call:
> (1) revoke API keys for the tenant and tell every server to clear its key cache, (2) evict the tenant's
> `DefaultRunner` from `TenantRunnerCache` with a bounded drain
> (`--tenant-deletion-drain-timeout-s`, default 30s),
> (3) evict the tenant's `Database` from `TenantDatabaseCache`,
> (4) remove the tenant's compiler and agents under the fleet lock and call `remove_tenant_fleet_rows`,
> then (5) call `DatabaseAdmin::remove_tenant` (this function).
> Each step emits a structured audit event with duration. The bare
> library call skips steps 1-4 and leaves in-process state stale.
> Use it directly only for testing or for one-shot scripts where
> no `cloacina-server` instance is holding tenant caches.

## Requirements

### PostgreSQL Requirements

- **Version**: PostgreSQL 10+ (for SCRAM-SHA-256 password hashing)
- **Admin Privileges**: The admin user needs:
  - `CREATEDB` privilege
  - `CREATEROLE` privilege
  - Permission to create schemas
  - Permission to grant privileges
  - The `ADMIN` option on each tenant's server role, to make itself a member
    (CLOACINA-T-1080). On Postgres 16 and later the user that makes a role
    with `CREATEROLE` gets it, so a server user that made the role needs
    nothing more; a superuser is not needed. With a server role made by
    another user, the tenant's migration run fails with `permission denied to
    grant role`, and the server does not start: grant the server's user the role `WITH ADMIN OPTION`, or drop
    the role and let the server make it. Before Postgres 16, `CREATEROLE`
    alone allows the grant.

### Feature Requirements

- Only available when using the `postgres` feature
- Not available for SQLite deployments

## Error Handling

### Common Errors

1. **User Already Exists**
   ```
   AdminError::SqlExecution { message: "Failed to create user 'xyz_user': ..." }
   ```

2. **Invalid Schema Name**
   ```
   AdminError::InvalidConfig { message: "Schema name cannot be empty" }
   ```

3. **Insufficient Privileges**
   ```
   AdminError::SqlExecution { message: "Failed to create schema: permission denied" }
   ```

## Integration with DefaultRunner

The credentials returned by `DatabaseAdmin` are designed to work seamlessly with `DefaultRunner`:

```rust
// Create tenant
let creds = admin.create_tenant(config)?;

// Use credentials with DefaultRunner
let runner = DefaultRunner::with_schema(
    &creds.connection_string,
    &creds.schema_name
).await?;

// Execute workflows with full isolation
runner.execute(workflow).await?;
```

## Best Practices

1. **Secure Credential Storage**: Store returned credentials in a secrets management system
2. **Audit Logging**: Log tenant creation/deletion for compliance
3. **Connection String Parsing**: Consider parsing the admin connection to build tenant connection strings
4. **Error Recovery**: Wrap operations in proper error handling for production use
5. **Resource Limits**: Monitor total connection count across all tenants

## Python Bindings

The Database Admin API is also available in Python with identical functionality:

```python
import cloaca

# Create admin
admin = cloaca.DatabaseAdmin("postgresql://admin:password@localhost/db")

# Create tenant
config = cloaca.TenantConfig(
    schema_name="tenant_acme",
    username="acme_user",
    password=""  # Auto-generate
)
credentials = admin.create_tenant(config)

# Use with Python runner
runner = cloaca.DefaultRunner(credentials.connection_string)
```

## See Also

- [Python Database Admin API](../python-api/database-admin/)
- [Multi-Tenancy Architecture](../../explanation/service/multi-tenancy/)
- [Multi-Tenant Setup Guide](../../how-to/service/multi-tenant-setup/)
- [Python Multi-Tenancy Tutorial](../../tutorials/embed/06-multi-tenancy/)
- [Per-Tenant Credentials Example](https://github.com/colliery-io/cloacina/tree/main/examples/per_tenant_credentials)
