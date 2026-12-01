---
title: "Configuration"
description: "DefaultRunnerConfig: the execution and scheduling settings of the Cloaca runner"
sidebar:
  order: 70
---

`DefaultRunnerConfig` holds the execution and scheduling settings of a
[`DefaultRunner`](../runner/). The constructor accepts each field as an
optional keyword argument. A field that you do not set (`None`) gets the
engine default in the table. If the configuration is not valid, the
constructor raises `ValueError`.

```python
import cloaca

config = cloaca.DefaultRunnerConfig(max_concurrent_tasks=8, db_pool_size=20)
runner = cloaca.DefaultRunner.with_config("sqlite://workflows.db", config)
```

The `DefaultRunner` constructor has **no** `config=` keyword argument: use
`DefaultRunner.with_config`.

## Fields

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

Each time field is an integer in the unit that its name gives (seconds or
milliseconds). No field accepts a `timedelta` or a `Duration`. Each field has
a property that you can read and write.

## Methods

- `default()` (static): returns a `DefaultRunnerConfig` with all engine defaults.
- `to_dict()`: returns the configuration as a `dict`.

## See also

- **[DefaultRunner](../runner/)**: construction, database URLs, cron, triggers
- **[Task Decorator](../task/)**: the retry and timeout arguments of a task
- **[DatabaseAdmin](../database-admin/)**: tenant administration
- **[Environment Variables](../../python-environment-variables/)**: `CLOACINA_VAR_*` and `RUST_LOG`
