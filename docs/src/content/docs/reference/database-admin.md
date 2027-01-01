---
title: "DatabaseAdmin API Reference"
description: "API documentation for per-tenant database credential management"
sidebar:
  order: 20
---

`DatabaseAdmin` (`cloacina::database`) makes and removes the database users
and schemas of tenants. It works only with PostgreSQL, and it is in the crate
only when the `postgres` feature is on (the default). SQLite has no schemas,
so it has no SQLite form.

The [generated API reference](../api/rust/cloacina/database/admin/) gives the
signatures of `DatabaseAdmin`, `TenantConfig`, `TenantCredentials` and
`AdminError`. This page tells what the calls do to the database.

The connection string of `TenantCredentials` has the host, port and database
of the admin connection, with the credentials of the tenant user.

## Migrations at start

At each start, the server migrates the `public` schema. Then it calls
`list_migrated_tenant_schemas` (each non-system schema with a
`__diesel_schema_migrations` table) and runs `migrate_tenant_schema` for each
tenant schema. When a replica opens a tenant for the first time, it calls
`is_migrated_tenant_schema` and `migrate_tenant_schema`. See
[Upgrading the server](../../how-to/service/production-deployment/#upgrading-the-server).

## Passwords

If `password` is an empty string, `create_tenant` makes a random password of
32 letters and digits (about 190 bits), with `rand::rng()`, a
cryptographically secure generator. It needs no escape in a URL.

Cloacina does not store the tenant password. PostgreSQL keeps a hash of it,
as its `password_encryption` setting tells it. Only the
`TenantCredentials` of `create_tenant` hold the plain password. Send it to
the tenant through a secure channel.

## Database operations

### What `create_tenant` does

`create_tenant` first checks the schema name and the username. It refuses the
schema name `cloacina_global`. Then it takes the migration lock and does
these steps in one transaction. It takes the lock before the transaction
starts. Two creates of one tenant at once then run one after the other: the
first makes the tenant, the second gets `AdminError::TenantExists`.

1. **Refuse a user that exists.** If a role with the username exists and the
   schema exists, the call returns `AdminError::TenantExists`. If the role
   exists and the schema does not, the call returns
   `AdminError::InvalidConfig`. The user is then left from a dropped database,
   or a different database of the PostgreSQL server uses it. The text tells
   which, and the call does not take over the user. See
   [A tenant create fails and the tenant does not exist](../troubleshooting/#a-tenant-create-fails-and-the-tenant-does-not-exist).
2. **Make the schema**: `CREATE SCHEMA IF NOT EXISTS tenant_xyz`.
3. **Make the user**: `CREATE USER xyz_user WITH PASSWORD '...'`.
4. **Give the grants.**
   ```sql
   GRANT USAGE ON SCHEMA tenant_xyz TO xyz_user;
   GRANT CREATE ON SCHEMA tenant_xyz TO xyz_user;
   GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA tenant_xyz TO xyz_user;
   GRANT ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA tenant_xyz TO xyz_user;
   ALTER DEFAULT PRIVILEGES IN SCHEMA tenant_xyz GRANT ALL ON TABLES TO xyz_user;
   ALTER DEFAULT PRIVILEGES IN SCHEMA tenant_xyz GRANT ALL ON SEQUENCES TO xyz_user;
   ```
5. **Run the migrations**: `SET LOCAL search_path TO tenant_xyz, public` (the
   change ends with the transaction), then each Cloacina migration in the
   schema, under the migration lock.
6. **Make the build role**, here in the database `mydb`:
   `CREATE ROLE "tenant_xyz$build$mydb" LOGIN NOINHERIT`, with no password. If
   the role is there already, the call clears its password. The role gets grants
   on the build tables of the tenant only:
   ```sql
   GRANT USAGE ON SCHEMA tenant_xyz TO "tenant_xyz$build$mydb";
   GRANT SELECT, UPDATE ON tenant_xyz.workflow_packages TO "tenant_xyz$build$mydb";
   GRANT SELECT, INSERT, UPDATE (stored_at) ON tenant_xyz.workflow_registry TO "tenant_xyz$build$mydb";
   GRANT SELECT, INSERT, UPDATE ON tenant_xyz.catalog_packages TO "tenant_xyz$build$mydb";
   GRANT SELECT, INSERT, UPDATE ON tenant_xyz.catalog_versions TO "tenant_xyz$build$mydb";
   GRANT SELECT, INSERT, DELETE ON tenant_xyz.package_providers TO "tenant_xyz$build$mydb";
   GRANT SELECT, INSERT, DELETE ON tenant_xyz.package_artifacts TO "tenant_xyz$build$mydb";
   ```
7. **Make the server role.**
   - `CREATE ROLE "tenant_xyz$server$mydb" NOLOGIN NOINHERIT`: no password and no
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
     `GRANT "tenant_xyz$server$mydb" TO CURRENT_USER WITH INHERIT FALSE, SET TRUE`.
     Before PostgreSQL 16, a plain `GRANT`.

### The build role and the server role

`build_role_name(schema, database)` and `server_role_name(schema, database)`
give the role names. After each migration run, `migrate_tenant_schema` makes
each absent role and gives the grants again. Thus a tenant from an older
version gets the roles at the next server start. `ensure_build_role(schema)`
and `ensure_server_role(schema)` do the same for one schema, under the
migration lock. At start, the server runs `ensure_build_role` for `public`. It
runs `ensure_server_role` for `public` after it moves the global tables.

A role belongs to the PostgreSQL server, so its name holds the database:
`<schema>$build$<database>` and `<schema>$server$<database>`, with the schema in
lower case. The database is what `current_database()` answers. To get it, call
`Database::database_name()`.

A name that is longer than 63 bytes has a short
form. A database name with a character other than `a-z`, `0-9`, `_` and `-` also
gives the short form. That is the start of the schema name (40 characters, or 39 for the
server role), `$build$` or `$server$`, and 16 hex digits. The digits are the
start of the SHA-256 of the schema, a zero byte and the database.

After the grants, each of these calls looks for more roles of the schema. It
finds each one that holds a different database name and has a right in this
database. This is the
case after a rename, or in a copy of a database. The call takes these rights
away. Then it drops each of these roles that no other database uses. See
[One PostgreSQL server for each deployment](../../explanation/service/multi-tenancy/#one-postgresql-server-for-each-deployment).

A version before this one made `<schema>$build` and `<schema>$server`. The calls
do not touch them. `list_old_role_members(schemas)` gives the roles that are
members of them.

`issue_build_password(schema)` sets a new random password on the build role
and gives back a `BuildCredential` with the role and the password. The server
calls it each time it starts the compiler of a tenant, and writes the
password only into the database URL of that compiler.

The server pool of a tenant connects as the admin user. At each checkout, it
runs `SET ROLE "tenant_xyz$server$mydb"` (`Database::with_session_role`).

### The global schema (server only)

`split_global_schema()` moves the global tables (`SERVER_GLOBAL_TABLES`)
from `public` into the schema `cloacina_global` (`GLOBAL_SCHEMA`). It does
this in one transaction under the migration lock. It takes the lock before
the transaction starts. Servers that start together then run it one after the
other, and each reads the catalog as the one before left it. The server runs
it at each start, after the migrations of `public`. If there is nothing to
move, it changes nothing.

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

The migrations of `public` do not change `cloacina_global.delivery_outbox`.
Thus a PostgreSQL migration that changes `delivery_outbox` must also change
`cloacina_global.delivery_outbox`. Use `IF EXISTS` on the table and
`IF NOT EXISTS` on the column, because the statement runs in the migration
run of each schema (see [Contributing](../../contributing/)). At each start, after the move,
`split_global_schema()` compares the columns of the two tables: name, type
and nullability, not defaults. If the columns differ, the start stops, and
the error names each column that differs.

### What `remove_tenant` does

`remove_tenant` does these steps in one transaction. Each lock wait has a
limit of 5 seconds (`REMOVE_LOCK_TIMEOUT`). After a lock wait that gets to its
limit, and after a deadlock, the function runs the transaction again. It runs the
transaction 3 times at most.

1. **Delete the rows of the tenant in the admin schema** (`TENANT_ROWS`,
   `TENANT_FLEET_ROWS`). These are its API keys and their sessions, WebSocket
   tickets, local accounts, delivery outbox and reactor rows, agent limit,
   desired count, pools and agent rows. They are also the trusted keys,
   signing keys, package signatures, trust grants, secrets and tenants file
   declarations (`tenant_declarations`) of the tenant.
   The tenant is `schema_name`. If the admin schema does not have a table,
   the step skips it. The audit rows stay.
2. **Write one `tenant.removed` audit row**, while the schema exists.
3. **Drop the schema**: `DROP SCHEMA IF EXISTS tenant_xyz CASCADE`.
4. **Drop the user**: `DROP USER IF EXISTS xyz_user`. The username can be
   different from the schema name.
5. **Drop the build role and the server role**:
   `DROP ROLE IF EXISTS "tenant_xyz$build$mydb"` and
   `DROP ROLE IF EXISTS "tenant_xyz$server$mydb"`. Their grants went with the
   schema.
6. **Try to drop the roles of an earlier version**: `"tenant_xyz$build"` and
   `"tenant_xyz$server"`. When a different database uses one, it stays, and the
   call does not fail.

If a step fails, the transaction rolls back and the call returns the error.
A second call then finishes the removal. A call for a removed tenant
returns `Ok`.

:::caution
In production, use the HTTP route, not this library call.
:::

Before it calls `remove_tenant`, the server route
`DELETE /v1/tenants/{schema_name}` revokes the API keys of the tenant. It
drains its runner, removes its runner and database from the server caches,
and removes its compiler and agents. The library call alone does none of this, so the state in a
running server stays old. Use the library call only in tests, or in a script
when no `cloacina-server` holds tenant caches. See
[Decommission a Tenant](../../how-to/service/decommission-a-tenant/).

## Requirements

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

Without enough privileges, `create_tenant` returns
`AdminError::SqlExecution` (for example `Failed to create schema 'tenant_xyz': permission denied ...`).

## See also

- [Python Database Admin API](../python-api/database-admin/)
- [Multi-Tenancy Architecture](../../explanation/service/multi-tenancy/)
- [Multi-Tenant Setup Guide](../../how-to/embed/multi-tenant-setup/)
- [Per-Tenant Credentials Example](https://github.com/colliery-io/cloacina/tree/main/examples/features/workflows/per-tenant-credentials)
