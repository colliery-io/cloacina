---
title: "Configuration"
description: "Configuration surface for Cloaca: DefaultRunnerConfig, runner construction, retry, cron, multi-tenancy, and environment variables"
sidebar:
  order: 70
---

This page describes the configuration surface of the `cloaca` package:

- The `DefaultRunnerConfig` class and its fields
- The construction of a runner with a configuration
- The retry arguments of a task
- The registration of cron schedules
- The tenant administration types
- The environment variables that Cloaca reads

Each field, default and signature on this page comes from the binding source.

## DefaultRunnerConfig

This class holds the execution and scheduling settings of the runner.
The constructor accepts each field as an optional keyword argument.
If you do not set an argument (`None`), the field gets the engine default in the table.

### Constructor

```python
import cloaca

# Engine defaults
config = cloaca.DefaultRunnerConfig()

# The same, in explicit form
config = cloaca.DefaultRunnerConfig.default()

# Change some fields
config = cloaca.DefaultRunnerConfig(
    max_concurrent_tasks=8,
    task_timeout_seconds=600,
    db_pool_size=20,
)
```

If the configuration is not valid, the constructor raises `ValueError`.

### Fields

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `max_concurrent_tasks` | int | `4` | The maximum number of tasks that run at the same time |
| `scheduler_poll_interval_ms` | int | `100` | The poll interval of the scheduler, in milliseconds |
| `task_timeout_seconds` | int | `300` | The time limit of a task, in seconds. A task with its own `timeout_seconds` uses that value |
| `workflow_timeout_seconds` | int or None | `3600` | The time limit of an execution, in seconds. The property accepts `None` for no limit |
| `db_pool_size` | int | `10` | The size of the database connection pool |
| `enable_recovery` | bool | `True` | Recover the work in progress after a restart |
| `enable_cron_scheduling` | bool | `True` | Run the cron scheduler loop |
| `cron_poll_interval_seconds` | int | `30` | The poll interval of the cron scheduler, in seconds |
| `cron_max_catchup_executions` | int | `100` | The maximum number of missed fire times that one claim of a `run_all` schedule takes. The other fire times stay due for the next pass |
| `cron_enable_recovery` | bool | `True` | Recover lost cron executions |
| `cron_recovery_interval_seconds` | int | `300` | The interval of the cron recovery sweep, in seconds |
| `cron_lost_threshold_minutes` | int | `10` | The age at which the runner considers a cron execution lost |
| `cron_max_recovery_age_seconds` | int | `86400` | The maximum age of a cron execution that the runner can recover |
| `cron_max_recovery_attempts` | int | `3` | The maximum number of recovery attempts for one cron execution |

Each time field is an integer in the unit that its name gives (seconds or milliseconds).
No field accepts a `timedelta` or a `Duration`.

### Methods

- `default()` (static): returns a `DefaultRunnerConfig` with all engine defaults.
- `to_dict()`: returns the configuration as a `dict`.

Each field also has a property that you can read and write.

## Make a runner with a configuration

The `DefaultRunner` constructor takes only a database URL.
The constructor has **no** `config=` keyword argument.
To give a configuration, use the static method `with_config`.

```python
import cloaca

# Default configuration
runner = cloaca.DefaultRunner("sqlite://workflows.db")

# Custom configuration
config = cloaca.DefaultRunnerConfig(max_concurrent_tasks=8, db_pool_size=20)
runner = cloaca.DefaultRunner.with_config("sqlite://workflows.db", config)
```

### with_schema (PostgreSQL tenants)

`with_schema` connects the runner to one PostgreSQL schema, so that each tenant has its own schema.
It accepts only `postgresql://` and `postgres://` URLs.
The schema name must not be empty.
The schema name can contain only letters, digits and underscores.
If a check fails, `with_schema` raises `ValueError`.

```python
runner = cloaca.DefaultRunner.with_schema(
    "postgresql://user:pass@localhost:5432/cloaca",
    "tenant_acme",
)
```

### Database URLs

The URL selects the database backend.
Put the connection parameters in the URL.

```python
# SQLite in memory (tests)
cloaca.DefaultRunner("sqlite://:memory:")

# SQLite in a file. The runner ignores URL parameters and sets WAL itself.
cloaca.DefaultRunner("sqlite://workflows.db")

# PostgreSQL
cloaca.DefaultRunner("postgresql://user:pass@localhost:5432/cloaca")
```

`DefaultRunner` is also a context manager.
When the `with` block ends, the runner calls `shutdown()`.

```python
with cloaca.DefaultRunner("sqlite://workflows.db") as runner:
    result = runner.execute("my_workflow", cloaca.Context())
```

## Task retry configuration

The `@cloaca.task` decorator accepts the retry settings in two forms.
Use one form or the other, not both:

- The `retry_*` keyword arguments in the table below.
- The `retry=` argument with a `RetryPolicy` object.

The decorator also has a `timeout_seconds` argument.
It sets a time limit for that task only.
If you do not set it, the task uses the `task_timeout_seconds` of the runner.
The value must be greater than 0.

```python
@cloaca.task(
    id="resilient_task",
    retry_attempts=5,
    retry_backoff="exponential",   # "fixed" | "linear" | "exponential"
    retry_delay_ms=1000,
    retry_max_delay_ms=60000,
    retry_condition="transient",   # "never" | "transient" | "all"
    retry_jitter=True,
    timeout_seconds=120,
)
def resilient_task(context):
    return context
```

| Argument | Type | Meaning |
|----------|------|---------|
| `retry_attempts` | int | The number of retries after the first attempt |
| `retry_backoff` | str | `"fixed"`, `"linear"` or `"exponential"` |
| `retry_delay_ms` | int | The first delay between attempts, in milliseconds |
| `retry_max_delay_ms` | int | The maximum delay between attempts, in milliseconds |
| `retry_condition` | str | `"never"`, `"transient"` (retry only on transient errors) or `"all"` |
| `retry_jitter` | bool | Add a random jitter to each delay |

If `retry_backoff` or `retry_condition` has a different value, the decorator raises `ValueError`.

The [Task Decorator](../task/) reference gives the full list of arguments.
The list includes `on_success`, `on_failure`, `invokes` and `post_invocation`.

## Cron scheduling

No `CronSchedule` class exists.
To register and manage a cron schedule, use the methods of a `DefaultRunner`.
The read methods return plain dicts.

```python
runner = cloaca.DefaultRunner("sqlite://workflows.db")

# Register. The method returns the schedule ID (str).
schedule_id = runner.register_cron_workflow(
    "daily_report",      # workflow_name
    "0 9 * * *",         # cron_expression
    "UTC",               # timezone
)

# List the enabled schedules (list[dict]).
# Give all three arguments: enabled_only, limit, offset. None is accepted.
schedules = runner.list_cron_schedules(True, None, None)

# Enable, disable, update, delete
runner.set_cron_schedule_enabled(schedule_id, False)
runner.update_cron_schedule(schedule_id, "*/15 * * * *", "America/New_York")
runner.delete_cron_schedule(schedule_id)
```

`register_cron_workflow` also accepts the optional arguments `catchup_policy` and `max_active_runs`.

Each schedule dict has these keys: `id`, `workflow_name`, `cron_expression`,
`timezone`, `enabled`, `catchup_policy`, `max_active_runs`, `next_run_at`,
`last_run_at`, `created_at`, `updated_at`.
To read the execution history, call `get_cron_execution_history(schedule_id, limit, offset)`.
To read the statistics, call `get_cron_execution_stats(since)` with an RFC 3339 time.
The [DefaultRunner](../runner/) reference gives all the cron, trigger and reactor subscription methods.

## Tenant configuration

The tenant administration types are `DatabaseAdmin`, `TenantConfig` and `TenantCredentials`.
They need PostgreSQL support.
The wheel has them only when its `postgres` Cargo feature is on.
A custom build for SQLite only does not have them.
The published PyPI wheel turns on both backends, so `pip install cloaca` includes them.
No `cloaca[postgres]` extra exists (see [Installation](../../../how-to/install/)).

### TenantConfig

```python
import cloaca

# create_tenant generates the password
config = cloaca.TenantConfig(
    schema_name="tenant_acme",
    username="acme_user",
    password=None,
)

# Explicit password
config = cloaca.TenantConfig(
    schema_name="tenant_globex",
    username="globex_user",
    password="secure_password_123",
)
```

| Parameter | Type | Meaning |
|-----------|------|---------|
| `schema_name` | str | The PostgreSQL schema of the tenant |
| `username` | str | The database role that `create_tenant` makes for the tenant |
| `password` | str or None | The password of the tenant. You must give this argument. `None` or `""` tells `create_tenant` to generate a password |

You can read the properties `schema_name`, `username` and `password`, but you cannot change them.

### DatabaseAdmin

The constructor takes only a PostgreSQL admin URL.
It does **not** accept `connection_timeout`, `command_timeout` or `enable_ssl`.
Put the connection options in the URL.
The constructor refuses a URL that is not PostgreSQL.

```python
admin = cloaca.DatabaseAdmin("postgresql://admin:pass@localhost:5432/cloaca")

# Provision a tenant. The method returns TenantCredentials.
creds = admin.create_tenant(config)
print(creds.username, creds.connection_string)

# Remove a tenant
admin.remove_tenant("tenant_acme", "acme_user")
```

`create_tenant(config)` returns a `TenantCredentials` object.
Its read-only properties are `username`, `password`, `schema_name` and `connection_string`.
`remove_tenant(schema_name, username)` removes the tenant.
The [DatabaseAdmin](../database-admin/) reference gives the full tenant procedure.

## Environment variables

Cloaca reads these environment variables.
No `CLOACA_*` variables exist.

| Variable | Read by | Purpose |
|----------|---------|---------|
| `CLOACINA_VAR_<NAME>` | `cloaca.var("<NAME>")`, `cloaca.var_or("<NAME>", default)` | Values that you define, read at runtime |
| `RUST_LOG` | The first `DefaultRunner` in the process, when it starts its log output | The log filter, for example `info`, `debug` or `cloacina=debug`. The default is `info` |

`cloaca.var(name)` reads the environment variable `CLOACINA_VAR_` + `name` with no change of case.
If the variable does not exist, `cloaca.var` raises `KeyError`.
If the variable does not exist, `cloaca.var_or(name, default)` returns `default`.
Give the name in the same case as the environment variable.

```python
import cloaca

# Reads CLOACINA_VAR_DATABASE_URL (the name is in upper case, as in the variable)
database_url = cloaca.var_or("DATABASE_URL", "sqlite://default.db")

runner = cloaca.DefaultRunner(database_url)
```

The [Environment Variables](../../python-environment-variables/) reference gives the full rules of the variable registry.

## See Also

- **[DefaultRunner](../runner/)**: run workflows, cron, triggers, reactor subscriptions
- **[DatabaseAdmin](../database-admin/)**: provision tenants
- **[Task Decorator](../task/)**: all task arguments, retry included
