---
title: "Configure PostgreSQL Schema-Based Multi-Tenancy"
description: "Set up isolated, per-tenant workflow execution using PostgreSQL schemas"
sidebar:
  order: 40
---

This guide gives each tenant of an embedded runner its own PostgreSQL schema, and optionally its own database user.

## Create a runner for each tenant

`DefaultRunner::with_schema` creates the schema if it does not exist, runs the migrations in it, and gives a runner for that schema:

```rust
let tenant_a = DefaultRunner::with_schema(database_url, "tenant_a").await?;
let tenant_b = DefaultRunner::with_schema(database_url, "tenant_b").await?;
```

Schema names must obey the [schema naming rules](../../../reference/configuration/#schema-naming-rules). Without PostgreSQL, give each tenant its own SQLite file.

A runner works only in its own schema. If you drop the schema while the runner runs, each database call of the runner returns an error that names the schema: `the schema 'tenant_a' does not exist, or this role cannot use it`. The runner reads and writes nothing in `public`. Shut the runner down before you remove its schema. The check is one more round trip at each connection checkout.

## Give each tenant its own database user

`DatabaseAdmin::create_tenant` creates a schema and a database user that can reach only that schema. The admin user needs the `CREATE` right on the database and `CREATEROLE`. With an empty password, it makes a password:

```rust
let admin = DatabaseAdmin::new(Database::new(admin_url, "cloacina", 10));
let creds = admin.create_tenant(TenantConfig {
    schema_name: "tenant_secure".to_string(),
    username: "secure_user".to_string(),
    password: "".to_string(),
}).await?;
let runner = DefaultRunner::with_schema(&creds.connection_string, &creds.schema_name).await?;
```

`create_tenant` also makes the roles `<schema>$build` and `<schema>$server`. A PostgreSQL role belongs to the PostgreSQL server, not to one database. When two databases of one server have a tenant with the same schema name, they share these two roles. If you set a password on `<schema>$build`, that login opens the build tables of the schema in the two databases. Use a schema name in one database of a PostgreSQL server only, or give each database a PostgreSQL server of its own.

The tenant user needs no right on the database: its schema exists before the runner starts.

The tenant user does not own the tables, so it cannot run a migration. When a new version of the `cloacina` crate has migrations, run `admin.migrate_tenant_schema("tenant_secure")` as the admin user before you start the runner.

Keep the credentials in a secrets manager. `admin.remove_tenant(schema, username)` removes the tenant and its user. [Database Admin](../../../reference/database-admin/) gives the API.

## Migrate an existing single-tenant deployment

A single-tenant runner uses the `public` schema. To keep `public` as it is, add each new tenant with `with_schema`.

To move the existing data into a tenant schema, move each table of `public` in one transaction. Include the two bookkeeping tables, so that the runner does not run the migrations again:

```sql
BEGIN;
CREATE SCHEMA legacy_tenant;
ALTER TABLE __diesel_schema_migrations SET SCHEMA legacy_tenant;
ALTER TABLE cloacina_schema_release SET SCHEMA legacy_tenant;
ALTER TABLE workflow_executions SET SCHEMA legacy_tenant;
ALTER TABLE task_executions SET SCHEMA legacy_tenant;
ALTER TABLE contexts SET SCHEMA legacy_tenant;
-- ... the same for each other table of public
COMMIT;
```

Then start the runner with `with_schema(db_url, "legacy_tenant")`. This method is for the database of an embedded runner or the daemon. Do not use it on the database of a server: the server keeps its global tables in the schema `cloacina_global`.
