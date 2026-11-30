---
title: "Configuration Reference"
description: "Reference for the DefaultRunnerConfig fields and setters, the config.toml schema, and the server flags"
sidebar:
  order: 7
---

This page lists the configuration options of the Cloacina runtime. There are three places to set them:

- In code, with `DefaultRunnerConfig` (Rust API).
- In `~/.cloacina/config.toml`. `cloacinactl` reads it: the daemon uses it, and `server start` and `compiler start` forward its keys.
- With command-line flags and environment variables. The `cloacina-server` binary has no config file.

## Server flags (`cloacina-server`)

The `cloacina-server` binary takes these command-line flags. Most of them
also read an environment variable. `cloacinactl server start` forwards the
same settings. [Server Flags](../server-flags/) lists each flag with the
default of the code.

| Flag | Env var | Default | Purpose |
|------|---------|---------|---------|
| `--bind` | — | `127.0.0.1:8080` | HTTP listen address. Set `0.0.0.0:8080` to accept remote connections (containers, behind a proxy). The server has **one** HTTP port, or two when `--metrics-bind` is set. |
| `--metrics-bind` | `CLOACINA_METRICS_BIND` | — | Address of a separate listener for `/metrics` (for example `0.0.0.0:9090`). When set, `/metrics` is served only there and the main listener answers 404 for it. When not set, `/metrics` stays on `--bind` with no authentication. |
| `--alert-webhook-url` | `CLOACINA_ALERT_WEBHOOK_URL` | — | URL that gets a JSON `POST` when an execution ends. Not set = off. See [Alert on a Failed Run](../../how-to/service/alert-on-a-failed-run/). |
| `--alert-webhook-events` | `CLOACINA_ALERT_WEBHOOK_EVENTS` | `failed` | Outcomes that send an alert: `failed`, `completed`, `cancelled`, or `all`. |
| — | `CLOACINA_ALERT_WEBHOOK_SECRET` | — | Shared secret that signs each alert request. Environment only. |
| `--alert-webhook-timeout-s` | `CLOACINA_ALERT_WEBHOOK_TIMEOUT_S` | `10` | Seconds allowed for one alert request. |
| `--alert-webhook-max-attempts` | `CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS` | `8` | The most sends of one alert before it is dropped. |
| `--public-base-url` | `CLOACINA_PUBLIC_BASE_URL` | — | Public URL of the server, for the absolute links in an alert. |
| `--log-format` | `CLOACINA_LOG_FORMAT` | `text` | Format of the log lines on stderr: `text` or `json`. The log file under `--home` is JSON in both. |
| `--task-log-url-template` | `CLOACINA_TASK_LOG_URL_TEMPLATE` | — | URL of a task's logs in your log stack, with the placeholders `{tenant}`, `{execution_id}`, `{task}` and `{attempt}`. The web UI shows it as a link on each task. Not set = no link. See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/). |
| `--database-url` | `DATABASE_URL` | _(required)_ | Postgres or SQLite connection URL. |
| `--max-package-bytes` | `CLOACINA_MAX_PACKAGE_BYTES` | `104857600` | The largest package archive, in bytes, that an upload accepts. The server refuses a larger upload with status 413. |
| `--max-unpacked-bytes` | `CLOACINA_MAX_UNPACKED_BYTES` | `524288000` | The largest size, in bytes, that a package archive can unpack to. The server refuses a larger archive at upload and at load. The compiler, the agent and `cloacinactl` read the same setting. |
| `--agent-key-lifetime-days` | `CLOACINA_AGENT_KEY_LIFETIME_DAYS` | `30` | Days an agent key that the Kubernetes actuator mints stays valid. Docker actuator keys do not expire. |
| `--agent-key-rotate-days` | `CLOACINA_AGENT_KEY_ROTATE_DAYS` | `10` | Days left on an agent key at which the Kubernetes actuator replaces it and rolls the pods. At least `1` and less than the lifetime. See [Key expiry](../../explanation/service/security-model/#key-expiry). |
| `--database-wait-timeout-s` | `CLOACINA_DATABASE_WAIT_TIMEOUT_S` | `60` | Seconds to wait at start for the database to accept a connection, with retries. After it the server exits with an error. `0` = one try. |
| `--bootstrap-key` | `CLOACINA_BOOTSTRAP_KEY` | the server makes one | The platform admin key of a start with no live platform admin key. If it is not set, the server makes a key. At each bootstrap, the server writes the key to `<home>/bootstrap-key` (mode `0600`). |
| `--require-signatures` | `CLOACINA_REQUIRE_SIGNATURES` | off | Refuse a package upload with no signature, or with a signer that neither the tenant nor the verification org trusts. |
| `--verification-org-id` | `CLOACINA_VERIFICATION_ORG_ID` | — | UUID of the verification org of the server (optional). The server accepts a key of the verification org for every tenant, after the keys of the tenant. |
| `--tenant-runner-cache-size` | `CLOACINA_TENANT_RUNNER_CACHE_SIZE` | `256` | Warning limit on per-tenant runners; none is stopped at the limit. |
| `--tenant-deletion-drain-timeout-s` | `CLOACINA_TENANT_DELETION_DRAIN_TIMEOUT_S` | `30` | Seconds that `DELETE /v1/tenants/{name}` waits for the running work of the tenant. Then the server removes the runner of the tenant. |
| `--single-trust` | `CLOACINA_SINGLE_TRUST` | off | Every tenant is trusted as much as the server. On: packages load in the server process (their libraries opened, their Python modules imported) and `--default-executor default` is allowed; the server logs a warning at start. Off: packages load from the metadata document their compiler stored, no tenant code runs in the server, and every task goes to the fleet. See [Tenant code and the server process](../../explanation/service/security-model/#tenant-code-and-the-server-process). |
| `--default-executor` | `CLOACINA_DEFAULT_EXECUTOR` | `fleet`; `default` with `--single-trust` | Executor every task is dispatched to: `fleet` (the execution-agent fleet) or `default` (the in-process thread executor). `default` without `--single-trust` stops the start with an error that names the setting. An executor key that is not registered stops the start. |
| `--agent-heartbeat-interval-s` | `CLOACINA_AGENT_HEARTBEAT_INTERVAL_S` | `15` | The heartbeat interval (seconds) that the server gives to the agents. |
| `--agent-liveness-misses` | `CLOACINA_AGENT_LIVENESS_MISSES` | `3` | Missed heartbeats before the server marks an agent dead (dead after = interval × misses). |
| `--fleet-task-timeout-s` | `CLOACINA_FLEET_TASK_TIMEOUT_S` | `300` | Time limit (seconds) of a fleet task that sets none of its own. |
| `--fleet-task-timeout-max-s` | `CLOACINA_FLEET_TASK_TIMEOUT_MAX_S` | `86400` | Longest time limit (seconds) a fleet task can get; a task that asks for more gets this value. |
| `--fleet-graph-firings` | `CLOACINA_FLEET_GRAPH_FIRINGS` | `inline` | Where an agent runs a computation-graph firing: `inline` or `worker`. |
| `--fleet-artifact-fetch-wait-s` | `CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S` | `300` | How long (seconds) a fleet task waits, per attempt, while agents cannot fetch its package artifact; after that the attempt fails. `0`: the first failed fetch fails the attempt. |
| `--fleet-poll-timeout-s` | `CLOACINA_FLEET_POLL_TIMEOUT_S` | `30` | Time limit (seconds) of one poll of a poll trigger on an agent; the server waits this plus 10 s for the answer. |
| `--priority-aging-interval-s` | `CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS` | `120` | The ageing interval of waiting work, seconds: for each interval a task has waited, its priority in the order improves by one. `0`: no ageing. |
| `--context-warn-bytes` | `CLOACINA_CONTEXT_WARN_BYTES` | `1048576` (1 MiB) | Size in bytes above which a task context is logged as a warning and counted in `cloacina_context_size_warnings_total`. `0` = no warning. See [Context size limits](../../explanation/engine/context-management/#context-size-limits). |
| `--context-max-bytes` | `CLOACINA_CONTEXT_MAX_BYTES` | `16777216` (16 MiB) | Largest size in bytes of a task context. A task whose result or input context is larger fails and is not retried. One setting for the whole server, not per tenant. `0` = no limit. |
| `--cors-allowed-origins` | `CLOACINA_CORS_ALLOWED_ORIGINS` | not set | Comma-separated origins (`*` allows all). Not set: **CORS is off**, and browsers block clients on other origins. |
| `--cors-allowed-methods` | `CLOACINA_CORS_ALLOWED_METHODS` | `GET,POST,DELETE,OPTIONS` | Applies only when CORS is on. |
| `--cors-allowed-headers` | `CLOACINA_CORS_ALLOWED_HEADERS` | `authorization,content-type` | Applies only when CORS is on. |
| `--run-history-retention-days` | `CLOACINA_RUN_HISTORY_RETENTION_DAYS` | `0` (off) | Days to keep a finished execution and its rows before the retention task deletes them (`0` = keep for ever). See [Run history retention](../../how-to/service/production-deployment/#run-history-retention). |
| `--outbox-acked-retention-s` | `CLOACINA_OUTBOX_ACKED_RETENTION_S` | `0` (off) | Seconds to keep a `delivery_outbox` row after its ack. `0` = keep for ever: `delivery_outbox` grows until a period is set. |
| `--retention-interval-s` | `CLOACINA_RETENTION_INTERVAL_S` | `300` | Seconds between passes of the retention task. |
| `--task-output-max-bytes` | `CLOACINA_TASK_OUTPUT_MAX_BYTES` | `262144` (256 KiB) | Bytes of the end of each fleet task attempt's output (stdout and stderr) that are kept with the result. `0` = none. See [The end of a task's output](../../how-to/service/find-a-tasks-logs/#the-end-of-the-output-of-a-task). |
| `--task-output-retention-days` | `CLOACINA_TASK_OUTPUT_RETENTION_DAYS` | `30` | Days to keep the stored output of a task attempt, whether run-history retention is on or not (`0` = keep for ever). |
| `--reconcile-interval-s` | — | the default of the runner | Seconds between reconciler passes. |
| `--log-retention-days` | — | `14` | Daily-rotated log files to keep (`0` = unbounded). |
| `--home` | `CLOACINA_HOME` | `~/.cloacina` | Home directory for keys, logs, config. The flag wins over the variable. |
| `-v`, `--verbose` | — | off | Debug logging (overrides `RUST_LOG`). |

The server binary has **no config file**. Its settings are flags and
environment variables only. `~/.cloacina/config.toml` belongs to
`cloacinactl`. Its `server start` reads `database_url` and the keys of the
[`[server]` section](#server-section), and forwards them to the server.

The Helm chart `cloacina-server` sets some of these settings from its values:
`retention.*`, `fleetTaskTimeLimits.*`, `packages.*`, `context.*` and
`alertWebhook.*`. See [Environment Variables](../environment-variables/).

The server has one subcommand, `cloacina-server emit-openapi`. It prints the
OpenAPI 3.1 document to stdout, with no database.

For the deployment steps, see these guides:

- [Deploying the API Server](../../how-to/service/deploying-the-api-server/)
- [Running the server image](../../how-to/service/running-the-server-image/)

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
| `workflow_timeout` | `Option<Duration>` | `Some(3600s)` (1 hr) | The longest time that the blocking `execute()` call waits for an execution to finish. `None` turns the timeout off. It applies only to the wait of `execute()`; it does not limit the handles of `execute_async`. |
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
| `trigger_poll_timeout` | `Duration` | `30s` | Time limit of one trigger poll. |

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
with `config.set_tenant_id(...)`:

```rust
use cloacina::registry::PackageLoadMode;
use cloacina::security::SecretGrantMode;

let config = DefaultRunnerConfig::builder()
    // Concurrency
    .max_concurrent_tasks(8)
    .priority_aging_interval(Duration::from_secs(120))
    .scheduler_poll_interval(Duration::from_millis(200))
    .task_timeout(Duration::from_secs(600))
    .workflow_timeout(Some(Duration::from_secs(7200)))
    .db_pool_size(20)
    .enable_recovery(true)

    // Cron
    .enable_cron_scheduling(true)
    .cron_poll_interval(Duration::from_secs(60))
    .cron_max_catchup_executions(100)
    .cron_enable_recovery(true)
    .cron_recovery_interval(Duration::from_secs(300))
    .cron_lost_threshold_minutes(15)
    .cron_max_recovery_age(Duration::from_secs(86400))
    .cron_max_recovery_attempts(5)

    // Triggers
    .enable_trigger_scheduling(true)
    .trigger_base_poll_interval(Duration::from_secs(5))
    .trigger_poll_timeout(Duration::from_secs(60))

    // Registry
    .enable_registry_reconciler(true)
    .registry_reconcile_interval(Duration::from_secs(30))
    .registry_enable_startup_reconciliation(true)
    .registry_storage_path(Some(PathBuf::from("/custom/path")))
    .registry_storage_backend("database")

    // Signing
    .require_signatures(false)
    .verification_org_id(None)

    // Claiming
    .enable_claiming(true)
    .heartbeat_interval(Duration::from_secs(10))
    .stale_claim_sweep_interval(Duration::from_secs(30))
    .stale_claim_threshold(Duration::from_secs(60))

    // Executor routing
    .default_executor("default")
    .package_load_mode(PackageLoadMode::InProcess)
    .secret_grants(SecretGrantMode::Unrestricted)

    // Identity
    .runner_id(Some("runner-01".to_string()))
    .runner_name(Some("Primary Runner".to_string()))

    .build()?;
```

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

## config.toml

`~/.cloacina/config.toml` belongs to **cloacinactl**. The daemon reads it.
`cloacinactl server start` reads values from it, then runs the
`cloacina-server` binary, which reads no config file. See the
[CLI Reference](../cli/#configuration-file) for the full schema.

:::caution
With no file, `cloacinactl` uses the defaults and gives no message. A file
with a parse error gives a warning in the log, and `cloacinactl` ignores the
**full** file and uses the defaults. One unknown key is a parse error: the
schema is `deny_unknown_fields`.
:::

### Mapping to DefaultRunnerConfig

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

The server uses `DefaultRunnerConfig::builder().registry_storage_backend("database").build()`.

### `[server]` section

`cloacinactl server start` reads the `[server]` section and forwards its keys to the `cloacina-server` binary:

| config.toml Key | Default | Description |
|---|---|---|
| `server.default_executor` | not set | The executor key that gets every task. All work goes to this one executor. `"fleet"` sends all work to the [execution-agent fleet](../../explanation/service/execution-agent-fleet/). `"default"` is the in-process thread executor and needs single trust. Not set: `server start` does not forward it, and the server uses `fleet`, or `default` with single trust. An executor key that is not registered stops the server at start. Forwarded as `--default-executor`. |
| `server.single_trust` | not set | `true`: every tenant is trusted as much as the server; packages load and tasks may run in the server process. Forwarded as `--single-trust`. |
| `server.database_wait_timeout_s` | not set | Seconds the server waits at start for the database to accept a connection; `0` = one try. Forwarded as `--database-wait-timeout-s`. |
| `server.run_history_retention_days` | not set | Days to keep a finished execution; `0` keeps run history for ever. Forwarded as `--run-history-retention-days`. |
| `server.outbox_acked_retention_s` | not set | Seconds to keep an acked `delivery_outbox` row; `0` keeps the rows for ever. Forwarded as `--outbox-acked-retention-s`. |
| `server.retention_interval_s` | not set | Seconds between passes of the retention task. Forwarded as `--retention-interval-s`. |
| `server.task_output_max_bytes` | not set | Bytes of the end of each fleet task attempt's output that are kept; `0` keeps none. Forwarded as `--task-output-max-bytes`. |
| `server.task_output_retention_days` | not set | Days to keep the stored output of a task attempt; `0` keeps it for ever. Forwarded as `--task-output-retention-days`. |
| `server.fleet_task_timeout_s` | not set | Time limit (seconds) of a fleet task that sets none of its own, and of a graph firing on the fleet. Forwarded as `--fleet-task-timeout-s`. |
| `server.fleet_task_timeout_max_s` | not set | Longest time limit (seconds) a fleet task can get. Forwarded as `--fleet-task-timeout-max-s`. |
| `server.alert_webhook_url` | not set | URL that gets a JSON `POST` when an execution ends. Forwarded as the env var `CLOACINA_ALERT_WEBHOOK_URL`, not as an argument, because the URL can hold a token. |
| `server.alert_webhook_events` | `[]` | Execution outcomes that send an alert: `failed`, `completed`, `cancelled`, or `all`. An empty list is not forwarded. Forwarded as `--alert-webhook-events`. |
| `server.alert_webhook_timeout_s` | not set | Seconds allowed for one alert request. Forwarded as `--alert-webhook-timeout-s`. |
| `server.alert_webhook_max_attempts` | not set | The most sends of one alert. Forwarded as `--alert-webhook-max-attempts`. |
| `server.public_base_url` | not set | Public URL of the server, for the links in an alert. Forwarded as `--public-base-url`. |
| `server.task_log_url_template` | not set | URL of a task's logs in your log stack, with the placeholders `{tenant}`, `{execution_id}`, `{task}` and `{attempt}`. Forwarded as `--task-log-url-template`. |
| `server.verification_org_id` | not set | UUID of the verification org. Forwarded as `--verification-org-id`. |
| `server.reconcile_interval_s` | not set | Seconds between reconciler passes. Forwarded as `--reconcile-interval-s`. |
| `server.tenant_runner_cache_size` | not set | Warning limit on per-tenant runners. Forwarded as `--tenant-runner-cache-size`. |
| `server.tenant_deletion_drain_timeout_s` | not set | Seconds a tenant delete waits for running workflows. Forwarded as `--tenant-deletion-drain-timeout-s`. |
| `server.log_retention_days` | not set | Daily log files to keep; `0` keeps them all. Forwarded as `--log-retention-days`. |
| `server.log_format` | not set | `text` or `json`. Forwarded as `--log-format`. |
| `server.agent_heartbeat_interval_s` | not set | Heartbeat interval (seconds) of fleet agents. Forwarded as `--agent-heartbeat-interval-s`. |
| `server.agent_liveness_misses` | not set | Missed heartbeats before an agent is dead. Forwarded as `--agent-liveness-misses`. |
| `server.fleet_artifact_fetch_wait_s` | not set | Seconds a fleet task waits, per attempt, while agents cannot fetch its package artifact. Forwarded as `--fleet-artifact-fetch-wait-s`. |
| `server.fleet_graph_firings` | not set | Where an agent runs a computation-graph firing: `inline` or `worker`. Forwarded as `--fleet-graph-firings`. |
| `server.fleet_poll_timeout_s` | not set | Time limit (seconds) of one poll of a poll trigger on an agent. Forwarded as `--fleet-poll-timeout-s`. |
| `server.priority_aging_interval_s` | not set | The ageing interval of waiting work, seconds; `0`: no ageing. Forwarded as `--priority-aging-interval-s`. |
| `server.context_warn_bytes` | not set | Size in bytes above which a task context is logged as a warning. Forwarded as `--context-warn-bytes`. |
| `server.context_max_bytes` | not set | Largest size in bytes of a task context. Forwarded as `--context-max-bytes`. |
| `server.cors_allowed_origins` | `[]` | Origins allowed by CORS. An empty list is not forwarded. Forwarded as `--cors-allowed-origins`. |
| `server.cors_allowed_methods` | `[]` | Methods allowed by CORS. An empty list is not forwarded. Forwarded as `--cors-allowed-methods`. |
| `server.cors_allowed_headers` | `[]` | Request headers allowed by CORS. An empty list is not forwarded. Forwarded as `--cors-allowed-headers`. |
| `server.max_package_bytes` | not set | The largest package archive, in bytes, that an upload accepts. Forwarded as `--max-package-bytes`. |
| `server.max_unpacked_bytes` | not set | The largest size, in bytes, that a package archive may unpack to. Forwarded as `--max-unpacked-bytes`. |
| `server.agent_key_lifetime_days` | not set | Days an agent key of the Kubernetes actuator stays valid. Forwarded as `--agent-key-lifetime-days`. |
| `server.agent_key_rotate_days` | not set | Days left on an agent key at which it is replaced. Forwarded as `--agent-key-rotate-days`. |

`server start` does not forward a key with no value. The server then uses
its own default (see [Server flags](#server-flags-cloacina-server)). The
signing secret of the alert webhook has no key. Set the variable
`CLOACINA_ALERT_WEBHOOK_SECRET`: the server that `cloacinactl server start`
starts inherits it.

Each flag of `cloacina-server` has a key here, with these exceptions:
`--home`, `--verbose`, and the base flags of `server start`. The base flags
are `--bind`, `--metrics-bind`, `--database-url`, `--bootstrap-key` and
`--require-signatures`.

```toml
[server]
default_executor = "fleet"
run_history_retention_days = 30
fleet_task_timeout_s = 600
alert_webhook_url = "https://alerts.example.com/hook"
alert_webhook_events = ["failed", "cancelled"]
public_base_url = "https://cloacina.example.com"
```

Each key has a flag of the same name on `cloacinactl server start`, for example `--fleet-task-timeout-s <N>`. It also has the variable of the server setting, for example `CLOACINA_FLEET_TASK_TIMEOUT_S`. The order is: flag, variable, `config.toml` `[server]`, the default of the server. `--reconcile-interval-s` and `--log-retention-days` have no variable.

### `[compiler]` section

`local_addr` is the address that `cloacinactl compiler status` and
`compiler health` probe. `cloacinactl compiler start` reads the other keys
and forwards them to the `cloacina-compiler` binary:

| config.toml Key | Default | Description |
|---|---|---|
| `compiler.local_addr` | `"127.0.0.1:9000"` | Status and health address of the compiler. |
| `compiler.max_unpacked_bytes` | not set | The largest size, in bytes, that a package archive may unpack to. Forwarded as `--max-unpacked-bytes`. |
| `compiler.python_platforms` | `[]` | Platforms to vendor Python dependencies for, `<arch>-<os>`. An empty list is not forwarded. Forwarded as `--python-platform`. |
| `compiler.python_version` | not set | The Python to vendor for, `major.minor`. Forwarded as `--python-version`. |
| `compiler.python_index_url` | not set | The package index of the wheels. Forwarded as the env var `CLOACINA_COMPILER_PYTHON_INDEX_URL`, not as an argument, because the URL can hold a password. |
| `compiler.python_wheel_dir` | not set | A folder of wheel files. Forwarded as `--python-wheel-dir`. |
| `compiler.python_uv_cache_dir` | not set | The cache folder of `uv`. Forwarded as `--python-uv-cache-dir`. |
| `compiler.python_offline` | not set | `true`: vendor with no network. Forwarded as `--python-offline`. |
| `compiler.uv` | not set | The `uv` program. Forwarded as `--uv`. |
| `compiler.tenant_schema` | not set | Build only this tenant's packages. Forwarded as `--tenant-schema`. |
| `compiler.build_target` | not set | Run as a per-target compiler for this triple. Forwarded as `--build-target`. |
| `compiler.build_target_package` | not set | With `build_target`: build only this package. Forwarded as `--build-target-package`. |
| `compiler.cargo_flags` | `[]` | Cargo flags added to the default list. Each one is forwarded as `--cargo-flag=<flag>`. Not with `cargo_flags_replace`. |
| `compiler.cargo_flags_replace` | `[]` | The whole cargo flag list, defaults replaced. Each one is forwarded as `--cargo-flags-replace=<flag>`. |
| `compiler.cargo_target_dir` | not set | A shared cargo target folder. Forwarded as `--cargo-target-dir`. |
| `compiler.vendor_dir` | not set | `CARGO_HOME` of the cargo build. Forwarded as `--vendor-dir`. |
| `compiler.dev_workspace` | not set | Dev only: a local cloacina workspace. Forwarded as `--dev-workspace`. |
| `compiler.build_rlimit_cpu` | not set | `RLIMIT_CPU` of the cargo build, CPU-seconds. Forwarded as `--build-rlimit-cpu`. |
| `compiler.build_rlimit_mem` | not set | `RLIMIT_AS` of the cargo build, a string: bytes, or a size with `K`, `M` or `G`. Forwarded as `--build-rlimit-mem`. |
| `compiler.build_rlimit_files` | not set | `RLIMIT_NOFILE` of the cargo build. Forwarded as `--build-rlimit-files`. |
| `compiler.build_rlimit_procs` | not set | `RLIMIT_NPROC` of the cargo build. Forwarded as `--build-rlimit-procs`. |
| `compiler.log_retention_days` | not set | Daily log files to keep; `0` keeps all. Forwarded as `--log-retention-days`. |

Each key has a flag of the same name on `cloacinactl compiler start`.
`python_platforms` is `--python-platform`, and `cargo_flags` is
`--cargo-flag`. A key also has the variable of the compiler setting, where
there is one. The order is: flag, variable, `config.toml` `[compiler]`, the
default of the compiler. The time limits of the compiler,
`--build-timeout-s` and `--describe-timeout-s`, have no key. Set their
variables, or run `cloacina-compiler` yourself.

## Environment Variables

| Variable | Description |
|---|---|
| `DATABASE_URL` | Database connection URL of `server start`, `compiler start` and the `admin` commands |
| `CLOACINA_HOME` | Home folder of `cloacinactl`, the server and the compiler (default `~/.cloacina`) |
| `CLOACINA_BOOTSTRAP_KEY` | Bootstrap API key of the first start of `server start` |
| `CLOACINA_DEFAULT_EXECUTOR` | Executor key every task is dispatched to (overrides `[server].default_executor`; not set: `fleet`, or `default` with single trust) |
| `CLOACINA_SINGLE_TRUST` | `true`: single trust, tenant code runs in the server process (`--single-trust`) |
| `RUST_LOG` | Log filter (for example `info`, `debug`, `cloacina=trace`) |

[Environment Variables](../environment-variables/) lists all variables.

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
- [Environment Variables](../environment-variables/): all environment variables (server, compiler, agent, daemon, install script)
- [Server Flags](../server-flags/): every flag of `cloacina-server`, generated from the code
- [Metrics Catalog](../metrics-catalog/): the `cloacina_*` metrics
- [Cron Scheduling Architecture](../../explanation/engine/cron-scheduling/): how the cron settings change cron schedules
- [DatabaseAdmin API](../database-admin/): the database setup of tenants
