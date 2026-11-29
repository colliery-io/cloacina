---
title: "Configure PostgreSQL Schema-Based Multi-Tenancy"
description: "Set up isolated, per-tenant workflow execution using PostgreSQL schemas"
sidebar:
  order: 40
---

## Goal

This guide sets up PostgreSQL multi-tenancy. Each tenant's workflows run in a
separate database schema. As an option, each tenant can also have its own
database credentials, for a second layer of security.

## Prerequisites

- Cloacina in your project (`cloacina = "0.12"` in `Cargo.toml`)
- A running PostgreSQL server
- For per-tenant credentials: an admin user with the `CREATEDB` and `CREATEROLE` privileges

## 1. Create a runner for each tenant with `DefaultRunner::with_schema`

`DefaultRunner::with_schema` creates the PostgreSQL schema if it does not
exist. It runs the migrations in that schema, and gives a runner for that
schema:

```rust
use cloacina::runner::DefaultRunner;

let database_url = "postgresql://user:pass@localhost/cloacina";

let tenant_a = DefaultRunner::with_schema(database_url, "tenant_a").await?;
let tenant_b = DefaultRunner::with_schema(database_url, "tenant_b").await?;
```

The workflow state of `tenant_a` is separate from the state of `tenant_b`.

## 2. Provision tenants with `DatabaseAdmin`

`DatabaseAdmin` creates a schema **and** a database user for it in one step.
If you give an empty password, `DatabaseAdmin` makes a secure password:

```rust
use cloacina::database::{Database, DatabaseAdmin, TenantConfig};

let admin_db = Database::new(
    "postgresql://admin:admin_pass@localhost/cloacina",
    "cloacina",
    10,
);
let admin = DatabaseAdmin::new(admin_db);

let creds = admin
    .create_tenant(TenantConfig {
        schema_name: "tenant_secure".to_string(),
        username: "secure_user".to_string(),
        password: "".to_string(), // auto-generate
    })
    .await?;

// creds has the fields: username, password, schema_name, connection_string
```

Keep the `TenantCredentials` in a secrets manager (for example, HashiCorp
Vault). Give the connection string to the runner:

```rust
let runner = DefaultRunner::with_schema(
    &creds.connection_string,
    &creds.schema_name,
).await?;
```

To remove a tenant and its database user:

```rust
admin.remove_tenant(&creds.schema_name, &creds.username).await?;
```

### Why per-tenant credentials?

- **Isolation in the database**: each tenant user can access only its own schema.
- **Audit**: the PostgreSQL logs show the tenant user for each operation.
- **Credential rotation per tenant**: you can change the credentials of one tenant and not of the others.

## 3. Verify tenant isolation

This check shows that two tenants get different executions:

```rust
use cloacina::executor::WorkflowExecutor;
use cloacina::Context;

let tenant_a = DefaultRunner::with_schema(database_url, "test_tenant_a").await?;
let tenant_b = DefaultRunner::with_schema(database_url, "test_tenant_b").await?;

let result_a = tenant_a.execute_async("test_workflow", Context::new()).await?;
let result_b = tenant_b.execute_async("test_workflow", Context::new()).await?;

assert_ne!(result_a.execution_id, result_b.execution_id);
```

For more test patterns, see [Testing Workflows](../../embed/testing-workflows/).

## Alternative: one SQLite file for each tenant

If you do not need PostgreSQL, give each tenant its own SQLite file:

```rust
let runner = DefaultRunner::new("sqlite:///data/tenant_a.db").await?;
```

Each file is a separate database, so the file system keeps the tenants apart.
`DatabaseAdmin` and per-tenant credentials are for PostgreSQL only.

## Migrate an existing single-tenant deployment

A single-tenant deployment uses the `public` schema. You can change it to
schema-based tenancy and keep its data. There are two methods.

### Method 1: Move the existing data into a named schema

Move the existing tables into a new schema, then use that schema as a tenant.
Also move `__diesel_schema_migrations`, so that the runner does not run the
migrations again. Do the move in one transaction:

```sql
BEGIN;
CREATE SCHEMA legacy_tenant;

ALTER TABLE __diesel_schema_migrations SET SCHEMA legacy_tenant;
ALTER TABLE workflow_executions SET SCHEMA legacy_tenant;
ALTER TABLE task_executions SET SCHEMA legacy_tenant;
ALTER TABLE contexts SET SCHEMA legacy_tenant;
-- ... do the same for all Cloacina tables

COMMIT;
```

Then point the existing application at the new schema. Give each new tenant
its own schema:

```rust
let legacy = DefaultRunner::with_schema(db_url, "legacy_tenant").await?;
let new_tenant = DefaultRunner::with_schema(db_url, "new_customer").await?;
```

### Method 2: Run the two side by side

Keep the existing runner on the `public` schema. Add each new tenant in its
own schema:

```rust
// Existing single-tenant runner (public schema)
let legacy = DefaultRunner::new(db_url).await?;

// New multi-tenant runners
let tenant_a = DefaultRunner::with_schema(db_url, "tenant_a").await?;
let tenant_b = DefaultRunner::with_schema(db_url, "tenant_b").await?;
```

Schema names must obey the [schema naming rules](../../../reference/configuration/#schema-naming-rules).

## Related guides

- [Multi-Tenant Recovery](../multi-tenant-recovery/): recovery and migration when you have many tenants
- [Testing Workflows](../../embed/testing-workflows/): test patterns, with tests of tenant isolation
- [Performance Tuning](../performance-tuning/): the connection pool size, concurrency limits and monitoring
