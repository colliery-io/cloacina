---
title: "Configuration Reference"
description: "Reference for the DefaultRunnerConfig fields and setters, the DefaultRunnerBuilder methods and the schema naming rules"
sidebar:
  order: 7
---

This page lists the configuration options of the Cloacina runtime. There are three places to set them:

- In code, with `DefaultRunnerConfig` (Rust API).
- In `~/.cloacina/config.toml`. `cloacinactl` reads it: the daemon uses it, and `server start` and `compiler start` forward its keys. The [CLI Reference](../cli/#configuration-file) owns the file.
- With command-line flags and environment variables. The `cloacina-server` binary has no config file. Its flags are on [Server Flags](../server-flags/). Each flag has a `[server]` key of `config.toml` with the name of the flag in snake case.

## DefaultRunnerConfig

The `DefaultRunnerConfig` struct controls the runtime behaviour of the `DefaultRunner`. Make one with `DefaultRunnerConfig::builder()`:

```rust
use cloacina::runner::DefaultRunnerConfig;
use std::time::Duration;

let config = DefaultRunnerConfig::builder()
    .max_concurrent_tasks(8)
    .task_timeout(Duration::from_secs(600))
    .enable_cron_scheduling(false)
    .build()?;
```

`build()` returns `Result<DefaultRunnerConfig, ConfigError>`. It checks the
configuration (see [Validation constraints](#validation-constraints)). The
struct is `#[non_exhaustive]` and its fields are private. Read a value with
the getter of the same name. Make the struct only with
`DefaultRunnerConfig::builder()`.

### Concurrency

| Field | Type | Default | Description |
|---|---|---|---|
| `max_concurrent_tasks` | `usize` | `4` | The most task executions that run at the same time. It sets the semaphore size of the task executor. |
| `priority_aging_interval` | `Duration` | `120s` | The ageing interval of waiting work. For each interval that a task waits, its priority improves by one. Zero turns ageing off. |
| `scheduler_poll_interval` | `Duration` | `100ms` | How often the task scheduler looks for tasks whose dependencies are complete. |
| `task_timeout` | `Duration` | `300s` (5 min) | The longest time that one task can run. After it, the task times out. |
| `workflow_timeout` | `Option<Duration>` | `Some(3600s)` (1 hr) | The longest time that the blocking `execute()` call waits for an execution to complete, fail or be cancelled. `None` turns the timeout off. It applies only to the wait of `execute()`; it does not limit the handles of `execute_async`. |
| `db_pool_size` | `u32` | `10` | Number of database connections in the connection pool. |
| `enable_recovery` | `bool` | `true` | Whether the stale-claim sweeper runs. It takes back the task executions whose runner heartbeats expired. The sweeper is the *only* task recovery path. Turn it off only outside the standard runner loop. |

### Cron Scheduling

| Field | Type | Default | Description |
|---|---|---|---|
| `enable_cron_scheduling` | `bool` | `true` | Turns cron schedules on or off. When it is off, no cron schedule fires. |
| `cron_poll_interval` | `Duration` | `30s` | How often the cron scheduler looks for schedules that are due. |
| `cron_max_catchup_executions` | `usize` | `100` | The most missed fire times that one claim of a `run_all` schedule takes. It is a batch size, not a cap: the fire times beyond it stay due and the next pass takes them. The builder rejects values above `1000`; `0` is read as `1`. |
| `cron_enable_recovery` | `bool` | `true` | Whether the runner recovers lost or failed cron executions. |
| `cron_recovery_interval` | `Duration` | `300s` (5 min) | How often recovery looks for lost cron executions. |
| `cron_lost_threshold_minutes` | `i32` | `10` | Minutes after which recovery treats a started cron execution that is not complete as lost. |
| `cron_max_recovery_age` | `Duration` | `86400s` (24 hr) | Recovery ignores executions older than this. It stops an unlimited catch-up after a long outage. |
| `cron_max_recovery_attempts` | `usize` | `3` | The most recovery attempts of one cron execution. After them, recovery stops. |

### Trigger Scheduling

| Field | Type | Default | Description |
|---|---|---|---|
| `enable_trigger_scheduling` | `bool` | `true` | Turns triggers on or off. |
| `trigger_base_poll_interval` | `Duration` | `1s` | The base interval of the trigger checks. A trigger can set its own interval. |
| `trigger_poll_timeout` | `Duration` | `30s` | Time limit of one trigger poll. A trigger with a `poll_timeout` uses that limit. A provider member trigger has 60 s by default. |

### Registry

| Field | Type | Default | Description |
|---|---|---|---|
| `enable_registry_reconciler` | `bool` | `true` | Whether the registry reconciler runs. It finds new and removed workflow packages. If the registry backend fails to start, the runner logs an error and continues **with no** registry; then packaged workflows never load. |
| `registry_reconcile_interval` | `Duration` | `5s` | How often the reconciler looks for changes. |
| `registry_enable_startup_reconciliation` | `bool` | `true` | Whether the reconciler does a full pass at start. |
| `registry_storage_path` | `Option<PathBuf>` | `None` | Path of the filesystem registry storage. `None` uses `std::env::temp_dir()/cloacina_registry`, a temporary folder that a reboot can clear. |
| `registry_storage_backend` | `String` | `"filesystem"` | The storage backend: `"filesystem"`, `"sqlite"`, `"postgres"` or `"database"`. The last three all select the database storage. Another value is an error. The server uses `"database"`. |

### Task Claiming

With task claiming, more than one runner can share the work of one database.

| Field | Type | Default | Description |
|---|---|---|---|
| `enable_claiming` | `bool` | `true` | Whether task claiming is on. When it is on, a runner claims each task in the database before it runs the task. |
| `heartbeat_interval` | `Duration` | `10s` | How often a runner sends heartbeats for the tasks that it claimed. |
| `stale_claim_sweep_interval` | `Duration` | `30s` | How often the sweeper looks for claims whose heartbeats expired. |
| `stale_claim_threshold` | `Duration` | `60s` | The age of a heartbeat at which the claim is stale. Another runner can then claim the task. |

### Runner Identity

| Field | Type | Default | Description |
|---|---|---|---|
| `runner_id` | `Option<String>` | `None` | An optional unique ID of this runner. Logs and claims use it. |
| `runner_name` | `Option<String>` | `None` | An optional name of this runner. |

### Package Signing

| Field | Type | Default | Description |
|---|---|---|---|
| `require_signatures` | `bool` | `false` | When `true`, the registry reconciler verifies the stored signature of each package at load. It needs a signature row for the tenant of the runner or for `verification_org_id`, a live trusted key of one of the two, and a signature that verifies. The reconciler does not load a package that fails. |
| `verification_org_id` | `Option<UniversalUuid>` | `None` | The verification org of the load check. The reconciler uses it after the tenant of the runner. |
| `signature_trust_database` | `Option<Database>` | `None` | The database that holds the trusted keys of the load check. `None`: the database of the runner. |

### Executor Routing

| Field | Type | Default | Description |
|---|---|---|---|
| `default_executor` | `String` | `"default"` | The executor key that gets every task. `"default"` is the in-process thread executor. The server registers `"fleet"` for the agents. |
| `package_load_mode` | `PackageLoadMode` | `InProcess` | How the reconciler loads a package. `InProcess` opens its library, or imports its Python module, in this process. `MetadataOnly` registers it from the metadata document that its compiler stored, and opens no package code. The tasks then have no code in this process, and need an executor that sends them to agents. `cloacina-server` uses `MetadataOnly` unless it runs with `--single-trust`. |

### Context Size

| Field | Type | Default | Description |
|---|---|---|---|
| `context_warn_bytes` | `u64` | `1048576` (1 MiB) | Serialized size above which the runner logs a task context as a warning and counts it in `cloacina_context_size_warnings_total`. `0` = no warning. |
| `context_max_bytes` | `u64` | `16777216` (16 MiB) | Largest serialized size of a task context. A task whose result or input context is larger fails with `ExecutorError::ContextTooLarge` and is not retried, whatever its retry policy. `0` = no limit. |

Each has a getter and a setter of the same name. `context_limits()` returns both as a `ContextSizeLimits`. The server sets them from `--context-warn-bytes` and `--context-max-bytes`. The daemon and the Python `DefaultRunnerConfig` use the defaults. See [Context size limits](../../explanation/engine/context-management/#context-size-limits).

### Tenant

| Field | Type | Default | Description |
|---|---|---|---|
| `tenant_id` | `String` | `"public"` | The tenant namespace of the tasks of reconciled packages (`tenant::package::workflow::task`). Getter `tenant_id()`, setter `set_tenant_id()`. |

### Secret grants

| Field | Type | Default | Description |
|---|---|---|---|
| `secret_grants` | `SecretGrantMode` | `Unrestricted` | Which secrets an in-process task can read. `Unrestricted`: every secret that the secret resolver of the runner can read. `Declared`: only the secrets that the package of the task declares. The server uses `Declared`. |

### Validation constraints

`DefaultRunnerConfigBuilder::build()` returns
`Result<DefaultRunnerConfig, ConfigError>` and rejects:

| Constraint | Rule |
|---|---|
| `max_concurrent_tasks` | must be `> 0` |
| `scheduler_poll_interval` | must be `>= 10ms` |
| `db_pool_size` | must be `> 0` |
| `cron_max_catchup_executions` | must be `<= 1000` |
| `stale_claim_threshold` | must be greater than `heartbeat_interval` |

## DefaultRunnerConfigBuilder

Each setter takes and returns `self`, so you can chain them. Each field but
`tenant_id` has a setter of the same name. Set `tenant_id` after `build()`,
with `config.set_tenant_id(...)`.

## DefaultRunnerBuilder

`DefaultRunnerBuilder` makes a `DefaultRunner` with a database and a schema:

```rust
use cloacina::runner::DefaultRunnerBuilder;

// Single-tenant PostgreSQL
let runner = DefaultRunnerBuilder::new()
    .database_url("postgresql://user:pass@localhost/cloacina")
    .build()
    .await?;

// Multi-tenant with schema isolation
let tenant_runner = DefaultRunnerBuilder::new()
    .database_url("postgresql://user:pass@localhost/cloacina")
    .schema("tenant_acme")
    .with_config(config)
    .build()
    .await?;
```

| Method | Description |
|---|---|
| `database_url(&str)` | Sets the database connection URL. Required: `build()` returns an error without it. |
| `schema(&str)` | Sets the PostgreSQL schema of the tenant. Letters, digits and underscores only (see [Schema naming rules](#schema-naming-rules)). PostgreSQL only: `schema` with a SQLite URL gives a `Configuration` error at `build()`. |
| `with_config(DefaultRunnerConfig)` | Sets the full runner configuration. |
| `runtime(Runtime)` | Sets a scoped `Runtime` for this runner. The runner uses its registries in place of new ones. With neither `runtime` nor `runtime_arc`, the runner uses a new `Runtime` from the inventory (`Runtime::default()`). |
| `runtime_arc(Arc<Runtime>)` | Shares an existing `Arc<Runtime>`. It wins over `runtime(...)` when both are set. |
| `secret_resolver(Arc<dyn SecretResolver>)` | Sets the resolver of `context.secret(...)`. Not set: each secret read fails with "secrets backend not configured". |
| `default_executor(impl Into<String>)` | The executor key that gets every task (default `"default"`). |
| `build()` | `async`. Returns `Result<DefaultRunner, WorkflowExecutionError>`. It runs the migrations (or `setup_schema` when `schema` is set) and **starts the background services at once**: a new runner already polls. Call `shutdown()` before you drop it; `Drop` only logs a warning. |

## Mapping to DefaultRunnerConfig

The daemon sets these `DefaultRunnerConfig` fields:

| Source | DefaultRunnerConfig Field |
|---|---|
| The `--poll-interval` flag of `daemon start`, else `daemon.poll_interval_ms` (default `500` ms) | `cron_poll_interval`. It also sets the reconcile interval of the daemon. |
| `daemon.trigger_poll_interval_ms` | `trigger_base_poll_interval` |
| `daemon.cron_max_catchup` | `cron_max_catchup_executions` (unset = not overridden; the runtime default `100` applies) |
| `daemon.cron_recovery_interval_s` | `cron_recovery_interval` |
| `daemon.cron_lost_threshold_min` (default `10`) | `cron_lost_threshold_minutes` |

`daemon.log_level` (default `info`) sets the log level of the daemon. It takes
a level or a `RUST_LOG` filter. `RUST_LOG` wins over it, and `-v`/`--verbose`
(`debug`) wins over both.

The server uses `DefaultRunnerConfig::builder().registry_storage_backend("database").build()`. The Helm chart `cloacina-server` sets some server
settings from its values: `retention.*`, `fleetTaskTimeLimits.*`,
`packages.*`, `context.*` and `alertWebhook.*`.

## Schema naming rules

Cloacina checks each PostgreSQL schema name of a tenant (`DefaultRunner::with_schema`,
`DatabaseAdmin` tenant provisioning) before it uses the name in SQL. This
stops SQL injection. A schema name must obey all of these rules:

| Rule | Detail |
|---|---|
| Length | 1–63 characters (PostgreSQL `NAMEDATALEN` − 1). |
| First character | A letter (`a`–`z`, `A`–`Z`) or an underscore (`_`). |
| Other characters | Letters, digits or underscores only. No hyphens, dots, spaces or other symbols. ASCII only: Cloacina refuses Unicode letters. |
| Reserved names | Cloacina refuses `public`, `pg_catalog`, `information_schema` and `pg_temp`, in any case. |

| Valid | Invalid |
|---|---|
| `tenant_123` | `tenant-123` (hyphen) |
| `acme_corp` | `123abc` (starts with a digit) |
| `_private` | `tenant.123` (dot) |
| `production_api` | `public` (reserved) |

Cloacina refuses a name that breaks a rule with a `SchemaError` (`InvalidLength`,
`InvalidStart`, `InvalidCharacters` or `ReservedName`). Tenant usernames obey
the same rules, with their own reserved list of PostgreSQL role names
(`postgres`, `pg_*`).

## See Also

- [CLI Reference](../cli/): the `config.toml` schema and the `config get/set/list` commands
- [Environment Variables](../environment-variables/): the variables that no flag reads
- [Server Flags](../server-flags/): every flag of `cloacina-server`, generated from the code
- [Deploy the API server](../../how-to/service/deploying-the-api-server/) and [the server image](../../how-to/service/deploying-the-api-server/): the deployment steps
- [Metrics Catalog](../metrics-catalog/): the `cloacina_*` metrics
- [Cron Scheduling Architecture](../../explanation/engine/cron-scheduling/): how the cron settings change cron schedules
- [DatabaseAdmin API](../database-admin/): the database setup of tenants
