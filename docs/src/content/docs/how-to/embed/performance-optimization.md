---
title: "Performance Optimization"
description: "Tune Cloaca connection pooling and runner sizing for production workloads"
sidebar:
  order: 30
---

This guide shows the settings that tune a production runner. You set the size
of the runner in `DefaultRunnerConfig`. You set connection parameters on the
database URL.

> **Workflow design has a larger effect than these settings.** The split of
> work into tasks, the dependencies and the size of the context have the
> largest effect on performance. Read
> [Workflow Performance and Design Trade-offs](../../../explanation/embed/performance/)
> before you change the settings below.

## Tune the connection pool

The `db_pool_size` field of `DefaultRunnerConfig` sets the size of the
PostgreSQL connection pool. The default is 10. Cloacina does not read pool
parameters from the connection URL.

```python
import os
import cloaca

config = cloaca.DefaultRunnerConfig(
    db_pool_size=int(os.getenv("DB_POOL_SIZE", "20")),
)
runner = cloaca.DefaultRunner.with_config(os.environ["DATABASE_URL"], config)
```

For SQLite, the pool size is always 4. The runner ignores `db_pool_size` for
SQLite.

Cloacina gives the PostgreSQL URL query parameters to libpq. Thus the standard
libpq connection parameters work on the URL, for example `sslmode=require`,
`connect_timeout=10` or `application_name=cloacina_prod`:

```python
runner = cloaca.DefaultRunner.with_config(
    "postgresql://user:pass@host:5432/cloacina?"
    "sslmode=require&connect_timeout=10&application_name=cloacina_prod",
    config,
)
```

If the URL has no `gssencmode` parameter, Cloacina adds `gssencmode=disable`.
If you use GSSAPI encryption, set `gssencmode` on the URL.

`DefaultRunner.with_schema(url, schema)` takes no config. Thus each runner
for a schema uses the default pool size of 10. In a multi-tenant deployment,
plan `max_connections` of the database for 10 connections for each tenant
runner.

## Set the size of the runner with DefaultRunnerConfig

`DefaultRunnerConfig` sets the concurrency, the timeouts and the pool size of
the runner. Give it to `with_config`:

```python
import cloaca

config = cloaca.DefaultRunnerConfig()
config.max_concurrent_tasks = 16        # parallel task executions
config.db_pool_size = 20                # runner-side connection pool
config.task_timeout_seconds = 1800      # 30 min per task
config.workflow_timeout_seconds = 7200  # 2 hr per workflow

runner = cloaca.DefaultRunner.with_config(database_url, config)
```

- **`max_concurrent_tasks`** sets the number of tasks that run at the same
  time. The default is 4. Increase it for workloads that can use more
  parallel work. Keep it near `db_pool_size`, so that tasks do not wait for
  connections.
- **`db_pool_size`** sets the size of the connection pool of the runner. For a
  PostgreSQL workload with high concurrency, set it to `max_concurrent_tasks`
  or more.
- **`task_timeout_seconds`** sets the maximum time of one task. The default is
  300.
- **`workflow_timeout_seconds`** sets the maximum time of one execution. The
  default is 3600.

The [Configuration Reference](../../../reference/python-api/configuration/)
gives all the fields and their defaults.

## See Also

- [Workflow Performance and Design Trade-offs](../../../explanation/embed/performance/) - Why granularity, parallelism, and context size dominate performance
- [Configure a Database Connection URL](../backend-selection/) - SQLite and PostgreSQL URL parameters
- [Configuration Reference](../../../reference/python-api/configuration/) - Every configuration field
- [Multi-Tenancy Tutorial](../../../tutorials/embed/06-multi-tenancy/) - Multi-tenant performance considerations
