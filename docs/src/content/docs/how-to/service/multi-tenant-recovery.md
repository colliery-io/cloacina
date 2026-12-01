---
title: "Multi-Tenant Recovery"
description: "Guide for handling recovery in multi-tenant Cloacina deployments"
sidebar:
  order: 30
---

This guide tells how recovery works when Cloacina has many tenants. It shows
what to do after common failures, and how to monitor the health of each tenant.

:::note[Server-mode operators]
The examples below use the embedded `DefaultRunner` API. If you run
**`cloacina-server`**, you do not call these functions. The server makes a
`DefaultRunner` for each tenant at start and keeps it until you delete the
tenant. In the server, each tenant is a PostgreSQL schema. The recovery on this
page runs **in the runner of each tenant**.

The server looks for tenants with no runner at start and then every 30
seconds. It makes a runner for each tenant that has none. There is no
endpoint that restarts the runner of one tenant.

To recover a tenant that does not move its work on in server mode:

1. Restart the server process. The server makes the runner of each tenant
   again, and each runner starts its recovery.
2. The schema and its data stay across restarts. See the PostgreSQL section.
   To remove a tenant fully, see [Decommission a Tenant](../decommission-a-tenant/).
:::

## Automatic Recovery

Recovery is on by default. The recovery of each tenant is separate, so a
failure in one tenant does not affect the other tenants.

```rust
// The first runner creates the schema and runs the migrations
let runner1 = DefaultRunner::with_schema(db_url, "tenant_acme").await?;
// ... the work stops ...
runner1.shutdown().await?;

// The second runner recovers the work that stopped
let runner2 = DefaultRunner::with_schema(db_url, "tenant_acme").await?;
// - The schema exists (it is not created again)
// - The migrations are applied (they do not run again)
// - Claims with a stale heartbeat are released and their tasks run again
```

The recovery service is the stale claim sweeper. It runs when
`enable_claiming` and `enable_recovery` are both `true`. Both are `true` by
default. It works as follows:

- Every 30 seconds, it looks for task claims with a heartbeat older than 60
  seconds.
- It releases each stale claim and sets the task back to `Ready`. A runner
  then claims the task again.
- After 3 recoveries of one task, it sets the task to `Failed` with an
  `ABANDONED:` error.
- For the first 60 seconds after start, it ignores all claims. This stops
  false hits on tasks that other runners still run.

Key points:

- **On by default**: each runner has recovery unless you set `enable_recovery(false)`.
- **Separate for each tenant**: the recovery of one tenant does not affect another.
- **Automatic**: you do not need to do a manual step.
- **State stays**: the schemas and the data stay across restarts.

## Recovery Scenarios

### A runner stops during a tenant execution

When a runner stops during an execution, its claimed tasks have no live owner.
The recovery service finds them and sets them back to `Ready`.

1. Start the runner of the tenant again:

   ```rust
   let runner = DefaultRunner::with_schema(db_url, "tenant_acme").await?;
   ```

2. Wait. After the grace period, the runner finds the tasks with a stale
   heartbeat and runs them again. You do not need more code.

3. If the tenant uses cron schedules, look at the cron statistics.
   `get_cron_execution_stats` counts the cron handoffs since a time. It
   gives an error when cron scheduling is off.

   ```rust
   let stats = runner
       .get_cron_execution_stats(chrono::Utc::now() - chrono::Duration::try_minutes(30).unwrap())
       .await?;

   info!("Lost cron handoffs: {}", stats.lost_executions);
   info!("Successful cron handoffs: {}", stats.successful_executions);
   ```

### A runner process for many tenants stops

If one process has runners for many tenants, start the runner of each tenant
again. The recovery of each tenant is separate:

```rust
let tenants = vec!["tenant_acme", "tenant_globex", "tenant_initech"];

for tenant_id in &tenants {
    info!("Recovering tenant: {}", tenant_id);

    // Each runner starts the recovery of its tenant's schema
    let runner = DefaultRunner::with_schema(db_url, tenant_id).await?;

    // Optional: look at the cron handoffs of the last hour
    let stats = runner
        .get_cron_execution_stats(chrono::Utc::now() - chrono::Duration::try_hours(1).unwrap())
        .await?;

    info!(
        "Tenant {}: {} total, {} successful, {} lost",
        tenant_id, stats.total_executions, stats.successful_executions, stats.lost_executions
    );
}
```

### Database failover (PostgreSQL)

When a PostgreSQL primary fails over to a replica, the old connection
pools stop. To recover:

1. If possible, shut down all the tenant runners:

   ```rust
   for (tenant_id, runner) in tenant_runners.drain() {
       if let Err(e) = runner.shutdown().await {
           warn!("Failed to shut down runner for {}: {}", tenant_id, e);
       }
   }
   ```

2. Make the runners again with the URL of the new primary:

   ```rust
   let new_db_url = "postgresql://cloacina:cloacina@new-primary:5432/cloacina";

   for tenant_id in &tenants {
       let runner = DefaultRunner::with_schema(new_db_url, tenant_id).await?;
       tenant_runners.insert(tenant_id.to_string(), runner);
   }
   ```

The new runners find the tasks with stale claims in the database and run them
again.

## PostgreSQL and SQLite: recovery differences

### PostgreSQL (one schema for each tenant)

With PostgreSQL, all tenants use one database, each in its own schema:

- **Shared infrastructure**: one database failover affects all tenants at the same time.
- **Schema scope**: `SET search_path` limits the recovery queries to the schema of the tenant.
- **Connection pools**: after a failover, make all the connection pools again.
- **Parallel recovery**: the runners of many tenants can recover at the same time, because the schemas are separate.

```rust
// PostgreSQL: all tenants use the same database URL and a different schema
let runner = DefaultRunner::with_schema(
    "postgresql://cloacina:cloacina@localhost:5432/cloacina",
    "tenant_acme"
).await?;
```

### SQLite (one file for each tenant)

With SQLite, each tenant has its own database file:

- **Physical isolation**: a corrupt database file affects only one tenant.
- **Separate backups**: you can back up and restore the file of each tenant separately.
- **No failover**: each file is a separate database, so no shared pool stops working.
- **WAL mode**: Cloacina sets the WAL (write-ahead log) journal mode and a 30-second busy timeout on each SQLite connection.

```rust
// SQLite: each tenant has its own database file
let runner = DefaultRunner::new("sqlite://./data/tenant_acme.db").await?;
```

If the database file of a SQLite tenant is corrupt, restore it from a backup.
This does not affect the other tenants:

1. Stop the runner of the tenant.
2. Copy the backup over the corrupt file:

   ```bash
   cp backups/tenant_acme.db data/tenant_acme.db
   ```

3. Start the runner again. The recovery service runs the tasks with stale
   claims again.

## Monitor tenant health

### Periodic health checks

Do periodic checks on all tenants to find problems early. This example uses
the cron statistics, so it applies to tenants with cron schedules:

```rust
async fn check_tenant_health(
    db_url: &str,
    tenant_ids: &[&str],
) -> Result<(), Box<dyn std::error::Error>> {
    for tenant_id in tenant_ids {
        let runner = DefaultRunner::with_schema(db_url, tenant_id).await?;

        let stats = runner
            .get_cron_execution_stats(
                chrono::Utc::now() - chrono::Duration::try_minutes(10).unwrap()
            )
            .await?;

        if stats.lost_executions > 0 {
            warn!(
                "Tenant {} has {} lost cron handoffs in the last 10 minutes",
                tenant_id, stats.lost_executions
            );
        }

        if stats.success_rate < 95.0 {
            warn!(
                "Tenant {} cron success rate is {:.1}% (below 95% threshold)",
                tenant_id, stats.success_rate
            );
        }

        runner.shutdown().await?;
    }

    Ok(())
}
```

### Logs and alerts

Use structured logs, so that you can filter the problems of one tenant:

```rust
use tracing::info_span;

for tenant_id in &tenants {
    let span = info_span!("tenant", id = tenant_id);
    let _guard = span.enter();

    let runner = DefaultRunner::with_schema(db_url, tenant_id).await?;
    // All log output in this scope has tenant.id
}
```

## Change from single-tenant to multi-tenant

You can keep an existing single-tenant deployment and add tenants next to it:

```rust
// The existing single-tenant application uses the public schema
let legacy_runner = DefaultRunner::new(db_url).await?;

// A new tenant uses its own schema
let tenant_runner = DefaultRunner::with_schema(db_url, "tenant_001").await?;

// The two run side by side
// The existing data stays in the public schema
// The data of the new tenant is in the tenant_001 schema
```

Key points:

- The existing data stays in the `public` schema.
- Each new tenant gets its own schema.
- You do not need to move data: the schemas are separate.
- You can move applications one at a time.
- Single-tenant and multi-tenant runners can run together.

To move the existing data into a named schema, see
[Configure PostgreSQL Schema-Based Multi-Tenancy](../../embed/multi-tenant-setup/#migrate-an-existing-single-tenant-deployment).

## Common Patterns

### Development and production

```rust
// Development: a short setup for tests
let dev_tenant = DefaultRunner::with_schema(
    "postgresql://localhost/dev_db",
    "test_tenant"
).await?;

// Production: the full configuration. Runtime settings are on
// DefaultRunnerConfig; give the built config to the runner builder
// with with_config.
let config = DefaultRunnerConfig::builder()
    .enable_recovery(true)
    .max_concurrent_tasks(10)
    .build()?;

let prod_tenant = DefaultRunner::builder()
    .database_url(&production_url)
    .schema(&tenant_id)
    .with_config(config)
    .build()
    .await?;
```

### Schema names

- Start with a letter or an underscore. Use only letters, digits and underscores.
- Examples: `tenant_001`, `acme_corp`, `customer_xyz`.
- Do not use special characters, spaces or hyphens.

For the full rules, see [schema naming rules](../../../reference/configuration/#schema-naming-rules).
For a working example, see the
[multi-tenant example](https://github.com/colliery-io/cloacina/tree/main/examples/features/workflows/multi-tenant).
