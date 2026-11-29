---
title: "DatabaseAdmin API Reference"
description: "API documentation for per-tenant database credential management"
sidebar:
  order: 20
---

The `DatabaseAdmin` module makes and removes the database users and schemas of
tenants. It works only with PostgreSQL.

## Overview

```rust
use cloacina::database::{Database, DatabaseAdmin, TenantConfig, TenantCredentials};
```

The module is in the crate only when the `postgres` feature is on. The
`postgres` feature is on by default. SQLite has no schemas, so this module
has no SQLite form.

## Types

### DatabaseAdmin

The administration interface for tenant provisioning.

```rust
pub struct DatabaseAdmin {
    // Private fields
}

impl DatabaseAdmin {
    /// Create a new database administrator
    pub fn new(database: Database) -> Self;

    /// Create a complete tenant setup (schema + user + permissions + migrations)
    pub async fn create_tenant(&self, tenant_config: TenantConfig) -> Result<TenantCredentials, AdminError>;

    /// Remove a tenant: its rows in the admin schema, its schema and its user
    pub async fn remove_tenant(&self, schema_name: &str, username: &str) -> Result<(), AdminError>;

    /// All non-system schemas (not `public`, not `cloacina_global`)
    pub async fn list_tenant_schemas(&self) -> Result<Vec<String>, AdminError>;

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

At each start, the server migrates the `public` schema. Then it calls
`list_migrated_tenant_schemas` and runs `migrate_tenant_schema` for each
tenant schema. When a replica opens a tenant for the first time, it calls
`is_migrated_tenant_schema` and `migrate_tenant_schema`. See
[Upgrading the server](../../how-to/service/production-deployment/#upgrading-the-server).

### TenantConfig

The configuration of a new tenant.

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

The credentials that `create_tenant` gives back.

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

The connection string has the host, port and database of the admin
connection, with the credentials of the tenant user.

### AdminError

The errors of the administration operations.

```rust
#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),

    #[error("Connection pool error: {0}")]
    Pool(String),

    #[error("SQL execution error: {message}")]
    SqlExecution { message: String },

    #[error("Invalid configuration: {message}")]
    InvalidConfig { message: String },

    #[error("Invalid schema name: {0}")]
    InvalidSchema(#[from] SchemaError),

    #[error("Invalid username: {0}")]
    InvalidUsername(#[from] UsernameError),

    #[error("tenant '{name}' already exists")]
    TenantExists { name: String },
}
```

## Examples

### Make a tenant

```rust
use cloacina::database::{Database, DatabaseAdmin, TenantConfig};

// Create admin connection
let admin_db = Database::new(
    "postgresql://admin:admin_pass@db.example.com/cloacina",
    "cloacina",
    10,
);
let admin = DatabaseAdmin::new(admin_db);

// Create tenant with auto-generated password
let creds = admin
    .create_tenant(TenantConfig {
        schema_name: "tenant_acme".to_string(),
        username: "acme_user".to_string(),
        password: "".to_string(), // Empty = auto-generate
    })
    .await?;

println!("Username: {}", creds.username);
println!("Connection: {}", creds.connection_string);
```

### Set the password

```rust
let creds = admin
    .create_tenant(TenantConfig {
        schema_name: "tenant_xyz".to_string(),
        username: "xyz_user".to_string(),
        password: "custom_secure_password".to_string(),
    })
    .await?;
```

### Remove a tenant

```rust
// Remove tenant and all associated data
admin.remove_tenant("tenant_xyz", "xyz_user").await?;
```

## Passwords

### Generated passwords

If `password` is an empty string, `create_tenant` makes a random password:

- **Length**: 32 characters.
- **Character set**: 62 characters: upper case letters, lower case letters and
  digits. The set has no symbols, so the password needs no escape in a URL.
- **Entropy**: about 190 bits.
- **Generator**: `rand::rng()`, a cryptographically secure generator that
  the operating system seeds.

### Password handling

1. Cloacina does not store the tenant password.
2. PostgreSQL keeps a hash of the password, as its `password_encryption`
   setting tells it.
3. `create_tenant` gives the password back in `TenantCredentials`. Send it to
   the tenant through a secure channel.
4. You can read the plain password only at creation time.

## Database operations

### What `create_tenant` does

`create_tenant` first checks the schema name and the username. It refuses the
schema name `cloacina_global`. Then it does these steps in one transaction:

1. **Refuse a tenant that exists.** If a role with the username exists, the
   call returns `AdminError::TenantExists`.

2. **Make the schema.**
   ```sql
   CREATE SCHEMA IF NOT EXISTS tenant_xyz
   ```

3. **Make the user.**
   ```sql
   CREATE USER xyz_user WITH PASSWORD '...'
   ```

4. **Give the grants.**
   ```sql
   GRANT USAGE ON SCHEMA tenant_xyz TO xyz_user;
   GRANT CREATE ON SCHEMA tenant_xyz TO xyz_user;
   GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA tenant_xyz TO xyz_user;
   GRANT ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA tenant_xyz TO xyz_user;
   ALTER DEFAULT PRIVILEGES IN SCHEMA tenant_xyz GRANT ALL ON TABLES TO xyz_user;
   ALTER DEFAULT PRIVILEGES IN SCHEMA tenant_xyz GRANT ALL ON SEQUENCES TO xyz_user;
   ```

5. **Run the migrations.**
   - `SET LOCAL search_path TO tenant_xyz, public`. The change ends with the
     transaction.
   - Run each Cloacina migration in the schema, under the migration lock.

6. **Make the build role.**
   - `CREATE ROLE "tenant_xyz$build" LOGIN NOINHERIT`, with no password.
   - Give grants on the build tables of the tenant only:
   ```sql
   GRANT USAGE ON SCHEMA tenant_xyz TO "tenant_xyz$build";
   GRANT SELECT, UPDATE ON tenant_xyz.workflow_packages TO "tenant_xyz$build";
   GRANT SELECT ON tenant_xyz.workflow_registry TO "tenant_xyz$build";
   GRANT SELECT, INSERT, DELETE ON tenant_xyz.package_providers TO "tenant_xyz$build";
   GRANT SELECT, INSERT, DELETE ON tenant_xyz.package_artifacts TO "tenant_xyz$build";
   ```

7. **Make the server role.**
   - `CREATE ROLE "tenant_xyz$server" NOLOGIN NOINHERIT`: no password and no
     login.
   - `GRANT USAGE ON SCHEMA tenant_xyz`. Then
     `GRANT SELECT, INSERT, UPDATE, DELETE` on each table of
     `SERVER_ROLE_TABLES` in the tenant schema, and `USAGE` on the sequences
     of those tables.
   - The role gets no `CREATE` and no default privileges. It gets no grant on
     a table of `SERVER_GLOBAL_TABLES` or of `SERVER_BOOKKEEPING_TABLES`.
     `SERVER_GLOBAL_TABLES` holds the API keys, accounts, sessions, tickets,
     audit rows, pools, limits, agents, the result inbox, and the signing and
     trusted keys. `SERVER_BOOKKEEPING_TABLES` holds the migration table and
     the release row.
   - The connected user becomes a member that can take the role. On
     PostgreSQL 16 and later:
     `GRANT "tenant_xyz$server" TO CURRENT_USER WITH INHERIT FALSE, SET TRUE`.
     Before PostgreSQL 16, a plain `GRANT`.

### The build role

The name of the build role is `build_role_name(schema)`: the schema name in
lower case, with `$build`. `migrate_tenant_schema` gives the grants again
after each migration run. It also makes the role if the role is absent.
`ensure_build_role(schema)` does the same for one schema. The server runs it
for `public` (`public$build`) at start. Each of these runs under the
migration lock.

`issue_build_password(schema)` sets a new random password on the build role.
It gives back a `BuildCredential` with the role and the password. The server
calls it each time it starts the compiler of a tenant. The server writes the
password only into the database URL of that compiler.

### The server role

The name of the server role is `server_role_name(schema)`: the schema name in
lower case, with `$server`. `migrate_tenant_schema` gives the grants again
after each migration run. It also makes the role if the role is absent. Thus
a tenant from an older version gets the role at the next server start.
`ensure_server_role(schema)` does the same for one schema.

The server pool of a tenant connects as the admin user. At each checkout, it
runs `SET ROLE "tenant_xyz$server"` (`Database::with_session_role`). The
server makes `public$server` at start, after it moves the global tables.

### The global schema (server only)

`split_global_schema()` moves the global tables (`SERVER_GLOBAL_TABLES`)
from `public` into the schema `cloacina_global` (`GLOBAL_SCHEMA`). It does
this in one transaction under the migration lock. The server runs it at each
start, after the migrations of `public`. If there is nothing to move, it
changes nothing.

`split_global_schema()` also makes `cloacina_global.delivery_outbox` one time.
It moves to this table each row of `public.delivery_outbox` that is not a
run-finished notice (`recipient = 'alert_webhook'`).

The table `cloacina_global.cloacina_global_layout` (`id = 1`, `written_by`,
`moved_at`) records the release that moved the tables. The release check of
each schema reads it:

- If the mark is more than one minor version ahead, the start stops.
- If the mark is one minor version ahead, nothing changes.

If a schema `cloacina_global` holds migrations (a tenant of that name), the
start stops. `create_tenant` refuses this name.

`migrate_public_schema()` runs the migrations of `public` with the search path
`public, cloacina_global`. Embedded use calls neither function, so its tables
stay where its migrations made them.

The migrations of `public` change `public.delivery_outbox` only. They do not
change `cloacina_global.delivery_outbox`. Thus a PostgreSQL migration that
changes `delivery_outbox` must also change `cloacina_global.delivery_outbox`.
Guard the second statement with `IF EXISTS`: a new database and embedded use
have no such table.

```sql
ALTER TABLE delivery_outbox ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE IF EXISTS cloacina_global.delivery_outbox
    ADD COLUMN IF NOT EXISTS attempts INTEGER NOT NULL DEFAULT 0;
```

The second statement runs in the migration run of each schema, so it must be
safe to run more than one time. At each start, after the move,
`split_global_schema()` compares the columns of the two tables: name, type and
nullability, not defaults. If the columns differ, the start stops. The error
names the two tables and each column that differs.

### What `remove_tenant` does

`remove_tenant` does these steps in one transaction. Each lock wait has a
limit of 5 seconds (`REMOVE_LOCK_TIMEOUT`).

1. **Delete the rows of the tenant in the admin schema** (`TENANT_ROWS`,
   `TENANT_FLEET_ROWS`). These are its API keys and their sessions, WebSocket
   tickets, local accounts, delivery outbox and reactor rows, agent limit,
   desired count, pools and agent rows. They are also the trusted keys,
   signing keys, package signatures, trust grants and secrets of the tenant.
   The tenant is `schema_name`. If the admin schema does not have a table,
   the step skips it. The audit rows stay.
2. **Write one `tenant.removed` audit row**, while the schema exists.
3. **Drop the schema**: `DROP SCHEMA IF EXISTS tenant_xyz CASCADE`.
4. **Drop the user**: `DROP USER IF EXISTS xyz_user`. The username can be
   different from the schema name.
5. **Drop the build role and the server role**:
   `DROP ROLE IF EXISTS "tenant_xyz$build"` and
   `DROP ROLE IF EXISTS "tenant_xyz$server"`. Their grants went with the
   schema.

If a step fails, the transaction rolls back and the call returns the error.
A second call then finishes the removal. A call for a tenant that is gone
returns `Ok`.

:::caution
In production, use the HTTP route, not this library call.
:::

The server route `DELETE /v1/tenants/{schema_name}` does these steps around
this call:

1. Revoke the API keys of the tenant and tell each server to clear its key
   cache.
2. Remove the `DefaultRunner` of the tenant from `TenantRunnerCache`. The
   drain has a time limit (`--tenant-deletion-drain-timeout-s`, default 30
   seconds).
3. Remove the `Database` of the tenant from `TenantDatabaseCache`.
4. Under the fleet lock, remove the compiler and the agents of the tenant,
   and call `remove_tenant_fleet_rows`.
5. Call `DatabaseAdmin::remove_tenant`.

Each step writes an audit event with its duration. The library call alone
does not do steps 1 to 4, so the state in a running server stays old. Use
the library call only in tests, or in a script when no `cloacina-server`
holds tenant caches.

## Requirements

### PostgreSQL requirements

The admin user needs these privileges:

- `CREATEROLE`, to make the tenant user and the tenant roles.
- `CREATE` on the database, to make schemas.
- The right to give the grants above.
- The `ADMIN` option on the server role of each tenant, to make itself a
  member.

On PostgreSQL 16 and later, the user that makes a role with `CREATEROLE` gets
the `ADMIN` option on it. Thus a server user that made the role needs nothing
more, and a superuser is not necessary. Before PostgreSQL 16, `CREATEROLE`
alone allows the grant.

If another user made the server role, the migration run of the tenant fails
with `permission denied to grant role`. The server then does not start. To
correct this, do one of these steps:

- Grant the role to the server user `WITH ADMIN OPTION`.
- Drop the role, and let the server make it.

## Errors

### Common errors

1. **The tenant exists**
   ```
   AdminError::TenantExists { name: "xyz_user" }
   ```

2. **The schema name is not valid**
   ```
   AdminError::InvalidSchema(SchemaError::InvalidLength { .. })
   ```

3. **The admin user has not enough privileges**
   ```
   AdminError::SqlExecution { message: "Failed to create schema 'tenant_xyz': permission denied ..." }
   ```

## Use with DefaultRunner

Give the credentials from `DatabaseAdmin` to `DefaultRunner::with_schema`:

```rust
use cloacina::executor::WorkflowExecutor;
use cloacina::Context;

let creds = admin.create_tenant(config).await?;

let runner = DefaultRunner::with_schema(
    &creds.connection_string,
    &creds.schema_name,
)
.await?;

let result = runner.execute("my_workflow", Context::new()).await?;
```

## Recommendations

1. Keep the credentials in a secrets manager.
2. Monitor the total number of database connections of all tenants.

## Python bindings

The Python package `cloaca` has the same API:

```python
import cloaca

admin = cloaca.DatabaseAdmin("postgresql://admin:password@db.example.com/cloacina")

# No password: the call makes one
config = cloaca.TenantConfig(
    schema_name="tenant_acme",
    username="acme_user",
)
credentials = admin.create_tenant(config)

runner = cloaca.DefaultRunner.with_schema(
    credentials.connection_string,
    credentials.schema_name,
)
```

## See also

- [Python Database Admin API](../python-api/database-admin/)
- [Multi-Tenancy Architecture](../../explanation/service/multi-tenancy/)
- [Multi-Tenant Setup Guide](../../how-to/service/multi-tenant-setup/)
- [Python Multi-Tenancy Tutorial](../../tutorials/embed/06-multi-tenancy/)
- [Per-Tenant Credentials Example](https://github.com/colliery-io/cloacina/tree/main/examples/features/workflows/per-tenant-credentials)
