---
title: "CLI Reference"
description: "Reference for cloacinactl: nouns, verbs, flags, environment variables, exit codes and configuration."
sidebar:
  order: 5
---

`cloacinactl` is the command-line interface of Cloacina. It does three things:

- It starts and stops local services (daemon, server, compiler).
- It talks to the HTTP API as a client.
- It edits the local config file `~/.cloacina/config.toml`.

Each command has the form **noun verb**. Four top-level commands have no
verb: `status`, `config`, `admin` and `completions`.

## Synopsis

```text
cloacinactl [GLOBAL FLAGS] <noun> <verb> [ARGS]
cloacinactl [GLOBAL FLAGS] <singleton> [ARGS]
```

## Global Flags

These flags apply to every subcommand.

| Flag | Default | Description |
|---|---|---|
| `-v`, `--verbose` | `false` | Debug logs on stderr. |
| `--home <PATH>` | `CLOACINA_HOME`, else `~/.cloacina` | The Cloacina home folder. All paths in the home folder follow it: config, logs, packages, sockets, PID files, bootstrap key. The flag wins over `CLOACINA_HOME`. `server start` and `compiler start` give the same home to the binary that they start. |
| `--profile <NAME>` | (the default profile of the config) | A named profile of `~/.cloacina/config.toml`. It gives the server URL, the API key and, if set, the tenant. |
| `--server <URL>` | (from the profile) | Replaces the server URL of the profile. It wins over all other server settings. |
| `--api-key <KEY>` | (from the profile) | Replaces the API key of the profile. It takes the [API key schemes](#api-key-schemes) below. |
| `--tenant <NAME>` | (from the profile), else `public` | Tenant name of the commands that act on a tenant. Replaces the tenant of the profile. With `config profile set`, the tenant to store in the profile. |
| `--json` | `false` | Same as `-o json`. |
| `-o`, `--output <FORMAT>` | `table` | Output format: `table`, `json`, `yaml` or `id`. |
| `--no-color` | `false` | Accepted, but it has no effect: no command reads it. |

## API Key Schemes

`--api-key` and the `api_key` field of a profile take these schemes:

| Scheme | Example | Behavior |
|---|---|---|
| Raw | `clk_a1b2c3...` | The API key itself. |
| `env:VAR` | `env:CLOACINA_API_KEY` | Reads the key from the named environment variable. An error if the variable is not set or is empty. |
| `file:PATH` | `file:/etc/cloacina/key` | Reads the first line of the file that is not empty, with no whitespace around it. |
| `keyring:NAME` | `keyring:prod` | Not available: `cloacinactl` refuses it with an error message. |

## Output Formats

| Format | Behavior |
|---|---|
| `table` (default) | Aligned columns. `cloacinactl` cuts long strings with `…`. The columns come from the keys of the first object, so deeply nested resources do not show well. |
| `json` | Pretty-printed JSON, one document for each response. |
| `yaml` | YAML, one document for each response. |
| `id` | One ID on each line: the `id` or `name` field of each object. Use it in shell pipelines: `cloacinactl execution list -o id \| xargs -n1 cloacinactl execution status`. |

## Exit Codes

`cloacinactl` uses a fixed set of exit codes (ADR-0003 §6), so that scripts
can tell the failures apart:

| Code | Meaning |
|---|---|
| `0` | Success. |
| `1` | User error: bad flags, missing files, failed validation, local I/O failure. |
| `2` | Network or transport failure: the daemon socket does not answer, the HTTP connection is refused. |
| `3` | Resource not found (HTTP 404). |
| `4` | Authentication failure (HTTP 401/403). |
| `5` | The server refused the request (HTTP 4xx/5xx other than 404/401/403). |

## Environment Variables

| Variable | Used By | Description |
|---|---|---|
| `CLOACINA_HOME` | All commands | The home folder, when `--home` is not given. |
| `DATABASE_URL` | `server start`, `compiler start`, `admin cleanup-events` | PostgreSQL or SQLite connection URL. The `--database-url` flag of the command wins over it. |
| `CLOACINA_BOOTSTRAP_KEY` | `server start` | The bootstrap platform admin key. If it is not set and no live platform admin key exists, the server makes one. `--bootstrap-key` wins over it. |
| `CLOACINA_METRICS_BIND` | `server start` | Address of a separate listener for `/metrics`. `--metrics-bind` wins over it. |
| `CLOACINA_REQUIRE_SIGNATURES` | `server start` | When set, the server verifies the package signature at upload. `--require-signatures` wins over it. |
| `CLOACINA_DEFAULT_EXECUTOR` | `server start` | Executor key of the server (`fleet`, or `default` with single trust). `--default-executor` wins over it; it wins over `[server].default_executor`. |
| `CLOACINA_SINGLE_TRUST` | `server start` | `true`: single trust; tenant code runs in the server process. Same as `--single-trust`. |
| `CLOACINA_MAX_UNPACKED_BYTES` | `server start`, `compiler start`, `daemon start`, `package validate`, `pack`, `publish` | The largest size, in bytes, that a package archive can unpack to (default `524288000`). |
| `CLOACINA_UV` | `package build`, `package publish`, `compiler start` | The `uv` program (default: `uv` on `PATH`). |
| `RUST_LOG` | All commands | Log filter (for example `info`, `debug`, `cloacina=debug`). `-v` / `--verbose` replaces it with `debug`. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | `server start` | When set, a `cloacina-server` built with the `telemetry` feature sends OpenTelemetry traces to this gRPC collector. |
| `OTEL_SERVICE_NAME` | `server start` | Service name in the OpenTelemetry spans. Default: `cloacina`. |
| `CLOACINA_VAR_<NAME>` | Workflow context | Read by `cloacina::var("NAME")` / `var_or` in Rust and `cloaca.var("NAME")` in Python. The `CLOACINA_VAR_` prefix is mandatory. |

[Environment Variables](../environment-variables/) lists all variables of the server, the compiler and the agent.

---

# Service Commands

These commands manage local services:

- `daemon start` runs the daemon **in the foreground, in the same process**. It has no daemonize option.
- `server start` and `compiler start` **exec** the binary of the same name from `PATH`.

Each `start` writes a PID file under `--home` first. `stop`, `status` and
`health` use the same `--home`.

:::caution
Use the same `--home` for `start` and `stop`. With a different `--home`, `stop` does not find the process.
:::

## `daemon`

The daemon is a small local scheduler. It does these things:

- It watches folders for `.cloacina` packages.
- It runs the reconciler.
- It registers the cron and custom-poll trigger schedules.

Its state is in `~/.cloacina/cloacina.db` (SQLite, WAL mode). The daemon has
no HTTP API. It has a Unix-domain health socket at `~/.cloacina/daemon.sock`.

### `daemon start`

```text
cloacinactl daemon start [--watch-dir <DIR>]... [--poll-interval <MS>]
                         [--log-retention-days <N>]
```

| Flag | Default | Description |
|---|---|---|
| `--watch-dir <DIR>` | (none) | One more package folder to watch. Repeatable. The daemon always watches the default folder (`~/.cloacina/packages/`). It merges the folders of the flags and of the config, and removes duplicates. |
| `--poll-interval <MS>` | `daemon.poll_interval_ms`, else `500` | Poll interval in milliseconds. It sets the periodic reconcile, the reconcile interval of the registry and the cron poll interval. The filesystem watcher finds changes at once; the periodic reconcile is the fallback. The flag wins over the key. |
| `--log-retention-days <N>` | `14` | Daily log files to keep in `~/.cloacina/logs/`. `0` keeps all. |

**Behavior:**

1. The daemon makes `~/.cloacina/packages/` and `~/.cloacina/logs/` if they do not exist.
2. It logs to stderr (text) and to `~/.cloacina/logs/cloacina.<date>.log` (JSON, a new file each day).
3. It reads `~/.cloacina/config.toml`, if the file exists, and sets the log level: `debug` with `-v`/`--verbose`, else `RUST_LOG`, else `daemon.log_level`.
4. It opens or makes `~/.cloacina/cloacina.db` (SQLite, WAL mode).
5. It merges the watch folders (default, flags, config).
6. It starts a `DefaultRunner` (cron and trigger schedulers, intervals from the flags and the config).
7. It starts a `FilesystemWorkflowRegistry` on all watch folders.
8. It does a first reconcile, which loads the packages that exist.
9. It opens the health socket at `~/.cloacina/daemon.sock`.
10. It runs the event loop. A filesystem change (after the debounce) starts a reconcile. `--poll-interval` is the periodic fallback.

**Signals:**

| Signal | Behavior |
|---|---|
| SIGINT (Ctrl-C) | Graceful stop. The daemon waits for running workflows up to `daemon.shutdown_timeout_s`. Exit 0. |
| SIGTERM | Same as SIGINT. |
| SIGHUP | The daemon reads `config.toml` again, updates the watch folders and starts a reconcile. No restart. |
| A second SIGINT during the stop | The daemon stops at once. Exit 1. |

### `daemon stop`

```text
cloacinactl daemon stop [--force]
```

Reads the PID file of the daemon and sends SIGTERM (SIGKILL with `--force`).
After SIGTERM, it waits up to 10 seconds for the process to stop. Exit 0
when the daemon stopped, or when the process was already gone. Exit 1 when
there is no PID file.

### `daemon status`

```text
cloacinactl daemon status
```

Connects to `~/.cloacina/daemon.sock` and prints a status table: health,
uptime, packages loaded, last reconcile.

### `daemon health`

```text
cloacinactl daemon health
```

A short health check through the Unix socket `<home>/daemon.sock`. It prints
`up` or `down`. Exit 0 if the daemon is up, 2 if not. Use it in scripts and
supervisor checks.

## `server`

The HTTP API server (`cloacina-server`), on PostgreSQL or SQLite. It serves
the [HTTP API](../http-api/) under the `/v1/` prefix, and the probes
`/health`, `/ready` and `/metrics` with no authentication.

### `server start`

```text
cloacinactl server start [--bind <ADDR>] [--metrics-bind <ADDR>]
                        [--task-log-url-template <URL>]
                        [--database-url <URL>]
                        [--bootstrap-key <KEY>]
                        [--require-signatures] [--verification-org-id <UUID>]
                        [--reconcile-interval-s <N>]
                        [--tenant-runner-cache-size <N>]
                        [--tenant-deletion-drain-timeout-s <N>]
                        [--log-retention-days <N>]
                        [--default-executor <KEY>] [--single-trust]
                        [--database-wait-timeout-s <N>]
                        [--run-history-retention-days <N>]
                        [--outbox-acked-retention-s <N>]
                        [--retention-interval-s <N>]
                        [--task-output-max-bytes <N>]
                        [--task-output-retention-days <N>]
                        [--fleet-task-timeout-s <N>]
                        [--fleet-task-timeout-max-s <N>]
                        [--fleet-graph-firings <inline|worker>]
                        [--fleet-poll-timeout-s <N>]
                        [--priority-aging-interval-s <N>]
                        [--alert-webhook-url <URL>]
                        [--alert-webhook-events <LIST>]
                        [--alert-webhook-timeout-s <N>]
                        [--alert-webhook-max-attempts <N>]
                        [--public-base-url <URL>]
                        [--log-format <text|json>]
                        [--agent-heartbeat-interval-s <N>]
                        [--agent-liveness-misses <N>]
                        [--fleet-artifact-fetch-wait-s <N>]
                        [--context-warn-bytes <N>]
                        [--context-max-bytes <N>]
                        [--cors-allowed-origins <LIST>]
                        [--cors-allowed-methods <LIST>]
                        [--cors-allowed-headers <LIST>]
                        [--max-package-bytes <N>]
                        [--max-unpacked-bytes <N>]
                        [--agent-key-lifetime-days <N>]
                        [--agent-key-rotate-days <N>]
```

| Flag | Env Var | Default | Description |
|---|---|---|---|
| `--bind <ADDR>` | | `127.0.0.1:8080` | Listen address. |
| `--metrics-bind <ADDR>` | `CLOACINA_METRICS_BIND` | (none) | Address of a separate listener for `/metrics`. When it is set, the server serves `/metrics` only there, and `--bind` answers 404 for it. When it is not set, `/metrics` is on `--bind`. |
| `--task-log-url-template <URL>` | `CLOACINA_TASK_LOG_URL_TEMPLATE` | (none) | URL of the logs of a task in your log stack, with the placeholders `{tenant}`, `{execution_id}`, `{task}` and `{attempt}`. The web UI shows it as a link on each task. Not set: no link. See [Task logs](#task-logs-cloacina-server). |
| `--database-url <URL>` | `DATABASE_URL` | (required) | Database connection URL. Examples: `sqlite:///path/to/cloacina.db`, `postgres://user:pass@host/dbname`. |
| `--bootstrap-key <KEY>` | `CLOACINA_BOOTSTRAP_KEY` | (the server makes one) | The platform admin key of a start with no live platform admin key. At each bootstrap, the server writes the key to `<home>/bootstrap-key` with mode `0600`, over an older file. The server refuses a value that it used before. |
| `--require-signatures` | `CLOACINA_REQUIRE_SIGNATURES` | `false` | Verify the package signature at upload. The signer must be a trusted key of the tenant (see [`trusted-key`](#trusted-key)), or of the verification org of `--verification-org-id`. |
| `--verification-org-id <UUID>` | `CLOACINA_VERIFICATION_ORG_ID` | (none) | UUID of the verification org of the server (optional). The server accepts a key of the verification org for every tenant, after the keys of the tenant. With none, each tenant trusts only its own keys. |
| `--reconcile-interval-s <N>` | | (the default of the runner) | Seconds between the reconciler passes that sync the workflow registry of the runner with the database. Use a higher value for a quiet production server, and a lower value for fast end-to-end tests. |
| `--tenant-runner-cache-size <N>` | `CLOACINA_TENANT_RUNNER_CACHE_SIZE` | `256` | Warning limit on the per-tenant `DefaultRunner` instances. Every tenant has a runner from the server start until the tenant is deleted. The server stops no runner at the limit. Above it, the server logs a warning. Each tenant uses up to 2 database connections on each replica. |
| `--tenant-deletion-drain-timeout-s <N>` | `CLOACINA_TENANT_DELETION_DRAIN_TIMEOUT_S` | `30` | The most seconds that a tenant delete waits for the running workflows of the tenant (step 2 of the 4 steps). After it, the server removes the runner. A task that ignored the cancel fails at its next database write, after the schema is dropped. |
| `--log-retention-days <N>` | | `14` | Daily log files to keep. `0` keeps all. Log files only: the retention settings below cover the database rows. |
| `--cors-allowed-origins <LIST>` | `CLOACINA_CORS_ALLOWED_ORIGINS` | (none: CORS off) | Comma-separated origins that CORS allows. `*` allows all origins. CORS is off until you set it. |
| `--cors-allowed-methods <LIST>` | `CLOACINA_CORS_ALLOWED_METHODS` | `GET,POST,DELETE,OPTIONS` | Comma-separated methods that CORS allows, when origins are set. |
| `--cors-allowed-headers <LIST>` | `CLOACINA_CORS_ALLOWED_HEADERS` | `authorization,content-type` | Comma-separated request headers that CORS allows, when origins are set. |

The name of this subcommand was `serve` in an earlier release.

The retention of execution history in the database has three settings:

- `--run-history-retention-days` / `CLOACINA_RUN_HISTORY_RETENTION_DAYS`: default `0`, off.
- `--outbox-acked-retention-s` / `CLOACINA_OUTBOX_ACKED_RETENTION_S`: default `0`, off. The server keeps the acked `delivery_outbox` rows, and the table grows.
- `--retention-interval-s` / `CLOACINA_RETENTION_INTERVAL_S`: default `300`.

See [Run history retention](../../how-to/service/production-deployment/#run-history-retention).

The stored output of task attempts has two settings:

- `--task-output-max-bytes` / `CLOACINA_TASK_OUTPUT_MAX_BYTES`: default `262144`, 256 KiB for each attempt. `0` keeps none.
- `--task-output-retention-days` / `CLOACINA_TASK_OUTPUT_RETENTION_DAYS`: default `30`. `0` keeps it for ever.

The retention task deletes stored output by its own period, also when the
retention of execution history is off. See
[The end of a task's output](../../how-to/service/find-a-tasks-logs/#the-end-of-the-output-of-a-task).

`server start` has every flag of `cloacina-server`. A test of `cloacinactl`
compares the two flag lists. Each setting in the tables of this section,
from `--verification-org-id` and `--reconcile-interval-s` to
`--agent-key-rotate-days`, has three sources:

1. A flag.
2. The environment variable of the setting.
3. A key of `[server]` in `config.toml`, with the name of the flag in snake case (for example `fleet_task_timeout_s = 600`, `cors_allowed_origins = ["https://ops.example.com"]`).

The first source that has a value wins. If no source has a value, `server
start` does not forward the setting, and the server uses its own default.
These settings are special:

- `--reconcile-interval-s` and `--log-retention-days` have no environment variable.
- `server start` gives the alert webhook URL to the server as the variable `CLOACINA_ALERT_WEBHOOK_URL`, not as an argument.
- The signing secret `CLOACINA_ALERT_WEBHOOK_SECRET` is an environment variable only. The server inherits it.

`server start` **execs the `cloacina-server` binary from `PATH`**, after it
writes `<home>/server.pid`. The install script installs only `cloacinactl`.
If you did not install `cloacina-server` (container image or cargo), `server
start` fails with "failed to exec cloacina-server". `server start` reads
`database_url`, `default_executor` and the other keys of `[server]` from
`config.toml`, and forwards them. The server process inherits the
environment of `server start`. So the server also gets the variables that
are not flags, for example `CLOACINA_FLEET_ACTUATOR`.

### Default executor (`cloacinactl server start` + `cloacina-server`)

One setting selects the executor of all tasks. The usual place is
`[server].default_executor` in `config.toml`. `cloacinactl server start`
reads it and forwards `--default-executor` to `cloacina-server` when it is
set. The flag and the variable below win over the config value. An executor
key that is not registered stops the server at start.

Without single trust, the server runs no tenant code in its process. It
loads each package from the metadata document that its compiler stored, and
every task goes to the agents. With `--default-executor default`, the start
then stops with an error that names `--single-trust`. See
[Tenant code and the server process](../../explanation/service/security-model/#tenant-code-and-the-server-process).

| Flag | Env Var | Default | Description |
|---|---|---|---|
| `--default-executor <KEY>` | `CLOACINA_DEFAULT_EXECUTOR` | `fleet`; `default` with `--single-trust` | The executor that gets every task. `fleet` sends it to the [execution-agent fleet](../../explanation/service/execution-agent-fleet/). `default` runs all work on the in-process thread executor and needs `--single-trust`. `cloacinactl server start` forwards it when it is set. You can also set it on `cloacina-server`. |
| `--single-trust` | `CLOACINA_SINGLE_TRUST` | off | The server trusts every tenant as much as itself. Packages load in the server process (libraries opened, Python modules imported), and `--default-executor default` is allowed. The server logs a warning at start. `cloacinactl server start` forwards it, also from `[server].single_trust = true`. |

### Task logs (`cloacina-server`)

These flags set the format of the log lines of the server, and the link from
a task to your log stack. See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/).

| Flag | Env Var | Default | Description |
|---|---|---|---|
| `--log-format <text\|json>` | `CLOACINA_LOG_FORMAT` | `text` | Format of the log lines of the server on stderr. `json` writes one JSON object on each line. The log file under `--home` is JSON in both. `cloacinactl server start` forwards it (`[server].log_format`). |
| `--task-log-url-template <URL>` | `CLOACINA_TASK_LOG_URL_TEMPLATE` | (none) | URL of the logs of a task in your log stack. The server fills in the placeholders `{tenant}`, `{execution_id}`, `{task}` and `{attempt}` for each task, percent-encoded. The task API then gives `log_url`, and the web UI shows a link. It must start with `http://` or `https://`. Not set, or empty: no link. `cloacinactl server start` forwards it. |

### Fleet agent liveness (`cloacina-server`)

These flags set the [execution-agent fleet](../../explanation/service/execution-agent-fleet/) and the task context. They are flags of the `cloacina-server` binary, and the variables below set them too. `cloacinactl server start` takes each of them, and also the key of `[server]` in `config.toml` with the same name in snake case (for example `agent_liveness_misses = 4`, `fleet_artifact_fetch_wait_s = 120`, `fleet_graph_firings = "worker"`).

| Flag | Env Var | Default | Description |
|---|---|---|---|
| `--agent-heartbeat-interval-s <N>` | `CLOACINA_AGENT_HEARTBEAT_INTERVAL_S` | `15` | The heartbeat interval (seconds) that the server gives to the agents. The server also checks agent liveness at this interval. A lower value finds a dead agent sooner and gets its work back sooner, but sends more heartbeats. |
| `--agent-liveness-misses <N>` | `CLOACINA_AGENT_LIVENESS_MISSES` | `3` | Missed heartbeats in a row before the server marks an agent dead and takes back its work. Dead after = interval × misses (default 45 s). |
| `--fleet-task-timeout-s <N>` | `CLOACINA_FLEET_TASK_TIMEOUT_S` | `300` | Time limit (seconds) of a fleet task that sets no limit, and of a graph firing that goes to an agent. |
| `--fleet-task-timeout-max-s <N>` | `CLOACINA_FLEET_TASK_TIMEOUT_MAX_S` | `86400` | The longest time limit (seconds) of a fleet task. A task that asks for more gets this value. It must not be below `--fleet-task-timeout-s`. |
| `--fleet-graph-firings <inline\|worker>` | `CLOACINA_FLEET_GRAPH_FIRINGS` | `inline` | Where an agent runs a graph firing: `inline` in the agent process, `worker` in a worker process with the limits, the time limit and the cancel of a task. Another value stops the server at start. |
| `--fleet-artifact-fetch-wait-s <N>` | `CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S` | `300` | How long (seconds) a fleet task waits, for each attempt, while the agents cannot fetch its package artifact. The server dispatches the task again after a delay (2 s, growing to 30 s), and the task uses no retry attempt. After the limit, the attempt fails. `0`: the first failed fetch fails the attempt. |
| `--fleet-poll-timeout-s <N>` | `CLOACINA_FLEET_POLL_TIMEOUT_S` | `30` | Time limit (seconds) of one poll of a poll trigger on an agent. The server waits this time plus 10 s for the answer. With no answer, it records the poll as missed and fires nothing. `0` stops the start. |
| `--priority-aging-interval-s <N>` | `CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS` | `120` | The ageing interval of waiting work, in whole seconds. For each interval that a task waits, its [priority](../../explanation/priority/) in the order of waiting work improves by one, never past 0. `0` turns ageing off. A value that is not a whole number stops the start. |
| `--context-warn-bytes <N>` | `CLOACINA_CONTEXT_WARN_BYTES` | `1048576` | Size in bytes above which the server logs a task context as a warning and counts it in `cloacina_context_size_warnings_total`. `0` turns the warning off. |
| `--context-max-bytes <N>` | `CLOACINA_CONTEXT_MAX_BYTES` | `16777216` | The largest size in bytes of a task context. A task whose result or input context is larger fails with the size, the limit and the largest keys in the error. The task gets no retry. `0` turns the limit off. |
| `--agent-key-lifetime-days <N>` | `CLOACINA_AGENT_KEY_LIFETIME_DAYS` | `30` | Days that an agent key from the Kubernetes actuator stays valid. After it, the server refuses the key with `401` `key_expired`. Agent keys of the Docker actuator do not expire. |
| `--agent-key-rotate-days <N>` | `CLOACINA_AGENT_KEY_ROTATE_DAYS` | `10` | Days left on an agent key when the Kubernetes actuator replaces it: a new key in the Secret, and the pods of every pool roll onto it. The actuator revokes the old key when the rollout of every pool is complete. At least `1` and less than `--agent-key-lifetime-days`, or the server does not start. See [Key expiry](../../explanation/service/security-model/#key-expiry). |

### Alert webhook (`cloacina-server`)

These flags send a JSON `POST` when an execution ends. They are flags of the `cloacina-server` binary, and the variables below set them too. `cloacinactl server start` takes the same flags and variables, and the keys `alert_webhook_url`, `alert_webhook_events`, `alert_webhook_timeout_s`, `alert_webhook_max_attempts` and `public_base_url` of `[server]` in `config.toml`. See [Alert on a Failed Run](../../how-to/service/alert-on-a-failed-run/).

| Flag | Env Var | Default | Description |
|---|---|---|---|
| `--alert-webhook-url <URL>` | `CLOACINA_ALERT_WEBHOOK_URL` | — | URL that gets the `POST`. Not set: off. |
| `--alert-webhook-events <LIST>` | `CLOACINA_ALERT_WEBHOOK_EVENTS` | `failed` | Outcomes that send an alert, comma-separated: `failed`, `completed`, `cancelled`, or `all`. |
| — | `CLOACINA_ALERT_WEBHOOK_SECRET` | — | Shared secret that signs each request (`X-Cloacina-Signature`). Environment only. |
| `--alert-webhook-timeout-s <N>` | `CLOACINA_ALERT_WEBHOOK_TIMEOUT_S` | `10` | Seconds allowed for one request. |
| `--alert-webhook-max-attempts <N>` | `CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS` | `8` | The most sends of one alert. After the last one, the server drops the alert. |
| `--public-base-url <URL>` | `CLOACINA_PUBLIC_BASE_URL` | — | Public URL of the server, for the absolute links in an alert. |

### Database wait and package limits (`cloacina-server`)

`cloacinactl server start` takes these flags and variables, and the `[server]` key of the same name in snake case.

| Flag | Env Var | Default | Description |
|---|---|---|---|
| `--database-wait-timeout-s <N>` | `CLOACINA_DATABASE_WAIT_TIMEOUT_S` | `60` | Seconds that `cloacina-server` waits at start for the database to accept a connection. It tries again with a growing delay (0.5 s, doubled each time, at most 5 s), and logs `Waiting for the database to accept connections` for each wait. After this time, it stops with an error that holds the last connection error. `0`: one try, no wait. The HTTP listener opens after the database answers and the migrations ran, so `/health` and `/ready` do not answer during the wait. |
| `--max-package-bytes <N>` | `CLOACINA_MAX_PACKAGE_BYTES` | `104857600` | The largest package archive, in bytes, that an upload accepts (100 MiB). A larger upload gets status 413 with the code `package_too_large`, and an error that names the size of the upload and the limit. |
| `--max-unpacked-bytes <N>` | `CLOACINA_MAX_UNPACKED_BYTES` | `524288000` | The largest size, in bytes, that a package archive can unpack to (500 MiB). The server refuses an upload that unpacks to more, and its package loader does not load one. The limits of 10,000 entries and of 10 times the archive size stay. `cloacina-compiler`, `cloacina-agent` and `cloacinactl package validate`, `pack` and `publish` take the same flag and variable. `cloacinactl daemon` reads the variable. Give each of them the same value. `cloacinactl compiler start` also takes the key `max_unpacked_bytes` of `[compiler]`. |

### `server stop` / `status` / `health`

These verbs are like the daemon verbs, with these differences:

- `stop` uses the PID file of the server.
- `status` and `health` send `GET /health` to the server of the profile.
- `status` prints `server: unconfigured` and exits with code 2 when no profile or `--server` is set.
- `health` exits 0 if the server is up, 2 if not.

## `compiler`

The compilation service (`cloacina-compiler`). It polls the database for
uploaded packages with `build_status = pending`. It compiles their source
into cdylib artifacts, and stores them back in the database. Like
`server start`, `compiler start` **execs the `cloacina-compiler` binary from
`PATH`**, after it writes `<home>/compiler.pid`.

### `compiler start` / `stop` / `status` / `health`

```text
cloacinactl compiler start [--bind <ADDR>] [--metrics-bind <ADDR>]
                          [--database-url <URL>]
                          [--poll-interval-ms <N>]
                          [--heartbeat-interval-s <N>]
                          [--stale-threshold-s <N>]
                          [--sweep-interval-s <N>]
                          [--max-unpacked-bytes <N>]
                          [--python-platform <ARCH-OS>]...
                          [--python-version <MAJOR.MINOR>]
                          [--python-index-url <URL>]
                          [--python-wheel-dir <DIR>]
                          [--python-uv-cache-dir <DIR>]
                          [--python-offline]
                          [--uv <PATH>]
                          [--tenant-schema <SCHEMA>]
                          [--build-target <TRIPLE>]
                          [--build-target-package <NAME>]
                          [--cargo-flag <FLAG>]... | [--cargo-flags-replace <FLAG>]...
                          [--cargo-target-dir <DIR>]
                          [--vendor-dir <DIR>]
                          [--dev-workspace <DIR>]
                          [--build-rlimit-cpu <SECONDS>]
                          [--build-rlimit-mem <SIZE>]
                          [--build-rlimit-files <N>]
                          [--build-rlimit-procs <N>]
                          [--log-retention-days <DAYS>]
```

| Flag | Default | Description |
|---|---|---|
| `--bind <ADDR>` | `127.0.0.1:9000` | Listen address of `/health` and `/v1/status`. |
| `--metrics-bind <ADDR>` | (none) | Address of a separate listener for `/metrics` (variable `CLOACINA_COMPILER_METRICS_BIND`). When it is set, the compiler serves `/metrics` only there, and `--bind` answers 404 for it. `compiler start` forwards it only when it is set. |
| `--database-url <URL>` | from `DATABASE_URL` | Connection URL (Postgres or SQLite). |
| `--poll-interval-ms <N>` | `2000` (the default of the binary) | How often the compiler polls for pending build rows, in milliseconds. |
| `--heartbeat-interval-s <N>` | `10` (the default of the binary) | Heartbeat interval during a build, in seconds. |
| `--stale-threshold-s <N>` | `60` (the default of the binary) | Seconds after which a stuck `building` row is stale, and the sweeper sets it back to `pending`. Use at least 3 times the heartbeat interval. |
| `--sweep-interval-s <N>` | `30` (the default of the binary) | Interval of the stale-row sweeper, in seconds. |
| `--max-unpacked-bytes <N>` | `524288000` | The largest size that a package archive can unpack to (variable `CLOACINA_MAX_UNPACKED_BYTES`). |
| `--python-platform <ARCH-OS>` | `aarch64-linux`, `x86_64-linux` | A platform to vendor Python dependencies for. Repeat it, or give a comma-separated list (variable `CLOACINA_COMPILER_PYTHON_PLATFORMS`). |
| `--python-version <MAJOR.MINOR>` | `3.11` | The Python to vendor for (variable `CLOACINA_COMPILER_PYTHON_VERSION`). |
| `--python-index-url <URL>` | PyPI | The package index of the wheels (variable `CLOACINA_COMPILER_PYTHON_INDEX_URL`). `compiler start` gives it to `cloacina-compiler` as that variable, not as an argument, because the URL can hold a password. |
| `--python-wheel-dir <DIR>` | (none) | A folder of wheel files (variable `CLOACINA_COMPILER_PYTHON_WHEEL_DIR`). |
| `--python-uv-cache-dir <DIR>` | the folder of `uv` | The cache folder of `uv` (variable `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR`). |
| `--python-offline` | off | Vendor with no network (variable `CLOACINA_COMPILER_PYTHON_OFFLINE`). |
| `--uv <PATH>` | `uv` on `PATH` | The `uv` program (variable `CLOACINA_UV`). |
| `--tenant-schema <SCHEMA>` | (none: `public`) | Build only the packages of this tenant. Run one compiler for each tenant (variable `CLOACINA_TENANT_SCHEMA`). |
| `--build-target <TRIPLE>` | (none: the primary compiler) | Run as a per-target compiler that builds for this triple (variable `CLOACINA_BUILD_TARGET`). |
| `--build-target-package <NAME>` | (none) | With `--build-target`: build only this package (variable `CLOACINA_BUILD_TARGET_PACKAGE`). |
| `--cargo-flag <FLAG>` | (none) | A cargo flag added to the default list. Repeat it. Write a value that starts with `-` as `--cargo-flag=<value>`. Not with `--cargo-flags-replace`. |
| `--cargo-flags-replace <FLAG>` | (none) | The full cargo flag list, in place of the defaults, with the subcommand first (usually `build`). Repeat it. |
| `--cargo-target-dir <DIR>` | the `target/` of the package | A shared cargo target folder for package builds. |
| `--vendor-dir <DIR>` | `~/.cargo` | `CARGO_HOME` of the cargo build: a vendored cargo home (variable `CLOACINA_COMPILER_VENDOR_DIR`). |
| `--dev-workspace <DIR>` | (none) | Development only: a local Cloacina workspace for the build patches (variable `CLOACINA_COMPILER_DEV_WORKSPACE`). |
| `--build-rlimit-cpu <SECONDS>` | (none) | `RLIMIT_CPU` of the cargo build, Linux (variable `CLOACINA_COMPILER_BUILD_RLIMIT_CPU`). |
| `--build-rlimit-mem <SIZE>` | `4G` | `RLIMIT_AS` of the cargo build: bytes, or a size with `K`, `M` or `G`; Linux (variable `CLOACINA_COMPILER_BUILD_RLIMIT_MEM`). |
| `--build-rlimit-files <N>` | `1024` | `RLIMIT_NOFILE` of the cargo build, Linux (variable `CLOACINA_COMPILER_BUILD_RLIMIT_FILES`). |
| `--build-rlimit-procs <N>` | `256` | `RLIMIT_NPROC` of the cargo build, Linux (variable `CLOACINA_COMPILER_BUILD_RLIMIT_PROCS`). |
| `--log-retention-days <DAYS>` | `14` | Daily log files to keep. `0` keeps all. |

`--bind`, `--metrics-bind`, `--database-url` and the four intervals are
flags only. Each other setting has three sources:

1. A flag.
2. The environment variable, where the compiler has one.
3. A key of `[compiler]` in `config.toml`: `max_unpacked_bytes`, `python_platforms`, `python_version`, `python_index_url`, `python_wheel_dir`, `python_uv_cache_dir`, `python_offline`, `uv`, `tenant_schema`, `build_target`, `build_target_package`, `cargo_flags`, `cargo_flags_replace`, `cargo_target_dir`, `vendor_dir`, `dev_workspace`, `build_rlimit_cpu`, `build_rlimit_mem`, `build_rlimit_files`, `build_rlimit_procs`, `log_retention_days`.

The first source that has a value wins. If no source has a value, `compiler
start` does not forward the setting, and `cloacina-compiler` uses its
default. You cannot give cargo flag additions and a replacement together, by
flags or by keys. `compiler start` then stops with a message that names
both. See [Run cloacina-compiler in Production](../../how-to/service/running-the-compiler/)
for what each setting does.

Two flags of `cloacina-compiler` are not flags of `compiler start`: the time
limits `--build-timeout-s` and `--describe-timeout-s`. Set them with their
variables (`CLOACINA_COMPILER_BUILD_TIMEOUT_S`,
`CLOACINA_COMPILER_DESCRIBE_TIMEOUT_S`), which `cloacina-compiler` inherits.
You can also run `cloacina-compiler` yourself. A test of `cloacinactl` holds
this list. Each new flag of `cloacina-compiler` must go into `compiler start`
or into this list.

`cloacina-compiler` vendors the dependencies of a Python package that you
publish with a `requirements.lock` and no `vendor/` folder. These are its
settings. `cloacinactl compiler start` takes each one, as above:

| Flag | Env | Default | Description |
|---|---|---|---|
| `--python-platform <ARCH-OS>` | `CLOACINA_COMPILER_PYTHON_PLATFORMS` | `aarch64-linux`, `x86_64-linux` | A platform to vendor for. Repeatable, or a comma-separated list. |
| `--python-version <MAJOR.MINOR>` | `CLOACINA_COMPILER_PYTHON_VERSION` | `3.11` | The Python of the wheels. |
| `--python-index-url <URL>` | `CLOACINA_COMPILER_PYTHON_INDEX_URL` | PyPI | The package index. |
| `--python-wheel-dir <DIR>` | `CLOACINA_COMPILER_PYTHON_WHEEL_DIR` | not set | A folder of wheel files: one more place to find wheels, next to the index. With `--python-offline`, the only source. |
| `--python-uv-cache-dir <DIR>` | `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR` | the folder of `uv` | The cache folder of `uv`. |
| `--python-offline` | `CLOACINA_COMPILER_PYTHON_OFFLINE` | off | No network: every wheel comes from the wheel folder, or else from the `uv` cache. |
| `--uv <PATH>` | `CLOACINA_UV` | `uv` on `PATH` | The `uv` program. |

See [Running the Compiler](../../how-to/service/running-the-compiler/#python-packages-vendoring-dependencies).

`stop`, `status` and `health` are like the `server` verbs:

- `stop` uses the PID file.
- `status` sends `GET /v1/status`.
- `health` sends `GET /health`.

:::caution
`compiler status` and `compiler health` probe the address in
`[compiler].local_addr` of `config.toml` (default `127.0.0.1:9000`). They do
**not** use the `--bind` of `compiler start`. If you start the compiler on
another bind address, set `compiler.local_addr` to the same address.
:::

## `agent`

The agent (`cloacina-agent`) has **no database connection**. It joins the
[fleet](../../explanation/service/execution-agent-fleet/) of a server. It
does these things:

- It registers over REST and opens the delivery WebSocket.
- It fetches compiled workflow cdylibs by digest.
- It runs the task and reports the result.

It is a separate binary, not a `cloacinactl` subcommand.

```text
CLOACINA_API_KEY=<KEY> cloacina-agent --server <URL>
               [--api-key-file <PATH>] [--ca-file <PATH>]
               [--agent-id <ID>] [--max-concurrency <N>] [--drain-seconds <N>]
               [--pool <NAME>] [--cpu <QTY>] [--memory <QTY>]
               [--reserved-memory <QTY>] [--task-address-space-factor <N>]
               [--warm-workers <N>] [--warm-worker-idle-seconds <N>]
               [--warm-worker-max-jobs <N>] [--warm-worker-max-memory-percent <N>]
               [--capabilities <TAG,TAG>] [--target-triple-override <TRIPLE>]
               [--cache-dir <PATH>] [--max-unpacked-bytes <N>]
               [--log-format <text|json>] [--task-output-masking <true|false>]
```

| Flag | Env Var | Default | Description |
|---|---|---|---|
| `--server <URL>` | `CLOACINA_SERVER` | (required) | Base URL of the server that the agent registers with (REST and WebSocket ticket). |
| (none) | `CLOACINA_API_KEY` | (required, or `--api-key-file`) | API key for REST and WebSocket authentication. Its tenant scope sets the tenants whose work the agent can get. The agent reads the variable once and removes it from its environment at start. The agent refuses `--api-key`: a key on the command line is in `/proc/<pid>/cmdline`, which a task can read. |
| `--api-key-file <PATH>` | `CLOACINA_API_KEY_FILE` | | File that holds the API key, in place of `CLOACINA_API_KEY`. Both together is an error. |
| `--ca-file <PATH>` | `CLOACINA_AGENT_CA_FILE` | | PEM file of CA certificates that the agent trusts for an `https://` server, in addition to the system roots. Use it for a mesh or a gateway whose certificate a private CA signs. A file that the agent cannot read, or that holds no certificate, stops the agent at start. See [Transport Security](../../how-to/service/transport-security/). |
| `--agent-id <ID>` | `CLOACINA_AGENT_ID` | (from the server) | An optional agent ID of your choice. If you do not give one, the server gives one. The Kubernetes actuator sets it to the name of the pod. |
| `--max-concurrency <N>` | `CLOACINA_AGENT_MAX_CONCURRENCY` | `4` | The most work packets that the agent runs at the same time. The server does not send more. A full agent refuses more packets. |
| `--drain-seconds <N>` | `CLOACINA_AGENT_DRAIN_SECONDS` | `25` | On SIGTERM, how long the agent lets its running work finish. Then it gives the rest back to the server and stops. From the signal on, it takes no new work. Keep it below the termination grace period of the pod. |
| `--pool <NAME>` | `CLOACINA_AGENT_POOL` | (none) | The [agent pool](../../explanation/service/execution-agent-fleet/#agent-pools) of the agent, registered as the capability `pool:<name>`. Not set: the server counts the agent in `default`. A task goes only to agents of its own pool. A task with no pool goes to `default`. |
| `--cpu <QTY>` | `CLOACINA_AGENT_CPU` | (none) | The total CPU that the agent offers to tasks, a Kubernetes quantity above zero (`4`, `500m`). The agent reports it at registration, and the server [places tasks](../../explanation/service/execution-agent-fleet/#how-a-task-is-placed) against it by their CPU requests. Not set: the agent reports none, and the server packs it by `--max-concurrency` only. A value that is not a quantity stops the agent at start. The agent does not limit the CPU of a task with it. |
| `--memory <QTY>` | `CLOACINA_AGENT_MEMORY` | (none) | The total memory of the agent, a Kubernetes quantity above zero (`32Gi`, `512Mi`): the memory limit of its pod. The agent reports it less `--reserved-memory` at registration, as the memory that it offers to tasks. The memory request of a task is its limit. A task with no request gets the offered memory divided by `--max-concurrency`. Not set: the agent reports none, and uses the memory limit of its own cgroup, when it has one, for the task limits. See [worker processes and limits](../../explanation/service/execution-agent-fleet/#worker-processes-and-limits). |
| `--reserved-memory <QTY>` | `CLOACINA_AGENT_RESERVED_MEMORY` | `128Mi` | The memory that the agent keeps for itself, a Kubernetes quantity or `0`. The agent takes it off `--memory` and offers the rest to tasks. An agent whose memory is not above this value does not start. The publish check of the server uses the default. |
| `--task-address-space-factor <N>` | `CLOACINA_AGENT_TASK_ADDRESS_SPACE_FACTOR` | `8` | The address-space ceiling of the worker process of a task (`RLIMIT_AS`, Linux): the memory limit of the task times this value, plus 64 GiB. It is a second limit behind the memory watchdog. `0`: no ceiling. |
| `--warm-workers <N>` | `CLOACINA_AGENT_WARM_WORKERS` | the value of `--max-concurrency` | The most idle [warm workers](../../explanation/service/execution-agent-fleet/#warm-workers) that the agent keeps. A warm worker is a worker process that keeps a package version loaded for the next task or graph firing of the same package version, tenant and memory limit. When one more comes, the oldest one stops. `0`: none; each work packet gets a new worker. |
| `--warm-worker-idle-seconds <N>` | `CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS` | `60` | The agent stops a warm worker that is idle for longer. |
| `--warm-worker-max-jobs <N>` | `CLOACINA_AGENT_WARM_WORKER_MAX_JOBS` | `100` | The number of work packets after which the agent replaces a worker process. A new worker of the same key loads the package. The old one takes work until the new one has loaded, then stops. `1` turns warm workers off. |
| `--warm-worker-max-memory-percent <N>` | `CLOACINA_AGENT_WARM_WORKER_MAX_MEMORY_PERCENT` | `50` | The agent stops a worker that holds more than this share of the memory limit of its work after a work packet, and does not use it again. |
| `--capabilities <TAG,TAG>` | | (none) | Capability tags that the agent sends at registration. |
| `--target-triple-override <TRIPLE>` | | (host triple) | Replaces the host target triple that the agent sends. You do not usually need it. The server sends only a cdylib built for the triple of the agent, so this flag is mainly for tests of that check. |
| `--cache-dir <PATH>` | `CLOACINA_AGENT_CACHE_DIR` | `<TMPDIR>/cloacina-agent-cache` | Where the agent keeps fetched cdylibs by digest. A cache hit skips the REST fetch. |
| `--max-unpacked-bytes <N>` | `CLOACINA_MAX_UNPACKED_BYTES` | `524288000` | The largest size, in bytes, that a package or provider archive can unpack to (500 MiB). The agent does not load a larger one. Use the value of the server. |
| `--log-format <text\|json>` | `CLOACINA_AGENT_LOG_FORMAT` | `text` | Format of the log lines of the agent on stdout. `json` writes one JSON object on each line. A line written while a task runs has the IDs of the task under `span`. See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/). |
| `--task-output-masking <true\|false>` | `CLOACINA_AGENT_TASK_OUTPUT_MASKING` | `true` | Replace the exact values of the secrets of a task with `***` in the output of its worker process: in the log of the agent and in the output sent with the result. Exact values only; see [What masking covers](../../how-to/service/find-a-tasks-logs/#what-masking-covers). |

The agent has no HTTP endpoint of its own. To see what it does, read its logs
and the fleet metrics of the server (`cloacina_fleet_*`). See
[Deploy an execution-agent fleet](../../how-to/service/deploy-an-execution-agent-fleet/).

---

# Client Commands

These commands talk to a running `cloacina-server` over HTTP. They use the
global `--profile`, `--server`, `--api-key` and `--tenant` flags. All of
them need authentication, except where this page says otherwise.

## `package`

### `package new <NAME> [--lang <LANG>] [--kind <KIND>] [--path <DIR>]`

Makes a package source tree in the standard layout. Local only.

| Flag | Default | Description |
|---|---|---|
| `--lang <python\|rust>` | `python` | Source language. |
| `--kind <workflow\|graph\|cron>` | `workflow` | Package shape. All three kinds are available for both languages. `cron` makes a workflow with a cron trigger (`#[trigger(on, cron)]` in Rust, `@cloaca.trigger(on=..., cron=...)` in Python). |
| `--path <DIR>` | `./<name>` | The folder to make. |

### `package build <DIR> [--release] [--vendor] [--python-version <V>] [--arch <ARCH>] [--platform <ARCH-OS>]... [--locked] [--no-lock]`

Local only. It does not contact the server. Exit 1 on missing files or a
failed build. What it does depends on `[metadata].language`.

**Rust.** It runs `cargo build` in `<DIR>`. The folder must have a
`Cargo.toml` and a `package.toml`. With `--release`, it builds the release
profile. The default is debug. The other flags have no effect.

**Python.** It locks the dependencies of the package:

1. It reads `[project].dependencies` of `<DIR>/pyproject.toml`.
2. It writes the pinned versions and hashes to `<DIR>/requirements.lock`.

It does not fill `vendor/`: the compiler vendors the dependencies of the lock
file when you publish the package. With `--vendor`, it also installs the
wheels of each target platform into `<DIR>/vendor/<platform>/`. It then
writes the Python version and the platforms into `[metadata.vendored]` of
`package.toml`. The package then has its dependencies, and the compiler uses
it as it is.

With no `pyproject.toml` or no dependencies, it prints that there is nothing
to lock, and exits 0. It needs `uv` on `PATH` (or its path in `CLOACINA_UV`),
except with `--locked` and no `--vendor`.

| Flag | Default | Description |
|---|---|---|
| `--vendor` | off | Also fill `vendor/<platform>/` and write `[metadata.vendored]`. Not with `--no-lock`. |
| `--python-version <MAJOR.MINOR>` | `3.11` | The Python of the lock, and of the vendored dependencies with `--vendor`. |
| `--arch <x86_64\|aarch64\|both>` | `both` | With `--vendor`: the CPU architecture of the Linux agents: `x86_64-linux`, `aarch64-linux`, or both. Not with `--platform`. |
| `--platform <ARCH-OS>` | — | A platform to vendor for. Needs `--vendor`. Repeatable. One of `aarch64-linux`, `x86_64-linux`, `aarch64-macos`, `x86_64-macos`, `x86_64-windows`. It replaces the platforms of `--arch`. |
| `--locked` | off | Use the existing `requirements.lock` as it is. Without it, the command resolves the versions again and writes the lock file again. |
| `--no-lock` | off | Do not read `pyproject.toml`, write no lock file, and do not change `vendor/`. |

The build fails in these cases:

- `uv` is not on the system. The error tells how to install it.
- `requires_python` excludes `--python-version`.
- `--locked` is on and there is no `requirements.lock`.
- Without `--vendor`: the compiler would refuse the lock file. It holds an option, a URL or a path, or it does not pin a dependency of `pyproject.toml`.
- Without `--vendor`: `requirements.lock` changed while `vendor/` holds the folders of an earlier `--vendor` build.
- With `--vendor`: a dependency has no wheel for a target. The error names it.
- With `--vendor`: `vendor/` holds an entry that is not a platform folder.

### `package validate <PATH> [--python-version <V>] [--max-unpacked-bytes <N>]`

Checks a package (a source folder or a `.cloacina` archive) against the
standard format, with no upload. Local only. It checks these things:

- The resolved manifest (closed schema).
- The language layout: Rust `Cargo.toml` and `src/lib.rs`, or the Python `workflow/` tree.
- Known errors: `__WORKSPACE__` placeholders that are still there, `#[computation_graph]` without `graph_name`, and a cron trigger that is also in `#[workflow(triggers = ...)]`.

For a Python package, it also checks the Python environment:

- `requires_python` must allow the Python that runs the package.
- The vendored dependencies must be for the same `major.minor`.
- Each platform of `[metadata.vendored]` must have its `vendor/<platform>/` folder.

The Python that runs the package is `--python-version` when you give it.
Else it is `[metadata.vendored].python_version`, else `3.11`.

It also checks that the package carries its dependencies. A package with a
`vendor/` folder passes. Without one, these rules apply:

- Dependencies in `pyproject.toml` need a `requirements.lock`.
- The lock file must pin each of them.
- The lock file can hold only pinned versions with hashes.

These are the checks of the compiler. `package pack` runs them too.

The command refuses a package that unpacks to more than
`--max-unpacked-bytes` / `CLOACINA_MAX_UNPACKED_BYTES` (default `524288000`,
500 MiB). For a source folder with a `vendor/` folder, it adds up the sizes of
the files. For an archive, it unpacks the archive. Give the value of the
server and the agents. `package pack` and `package publish` take the same
flag.

### `package pack <DIR> [--out <PATH>] [--sign <KEY_FILE>] [--max-unpacked-bytes <N>]`

Packs the source folder into a `.cloacina` archive: a tar and bzip2
**source** archive, with no compiled artifacts. The default of `--out` is
`<dir>/<name>.cloacina`. The command runs the checks of `package validate`
first. It prints the path of the archive as the one line on stdout.

`--sign <KEY_FILE>` signs the archive and writes the signature next to it as
`<archive>.sig` (for `demo.cloacina`: `demo.cloacina.sig`). The command
prints the path of the signature file on stderr. The signature is Ed25519
over the SHA-256 of the archive. The file is JSON with the fields `version`,
`algorithm`, `package_hash`, `key_fingerprint`, `signature` and `signed_at`.
It holds nothing secret.

The key file is an Ed25519 private key in PKCS#8 PEM, with no encryption, as
`openssl genpkey -algorithm ed25519` writes it. On Unix, the command refuses
a key file that the group or others can read: give it mode `600`. The
command reads the key on this machine and sends it nowhere. In these cases the
command exits 1 and writes no signature: the file does not exist, the file
has wider permissions, or the file is not such a key.

### `package publish <DIR> [--release] [--sign <KEY_FILE>] [--vendor] [--python-version <V>] [--arch <ARCH>] [--platform <ARCH-OS>]... [--locked] [--no-lock] [--max-unpacked-bytes <N>]`

Does `build`, then `pack`, then `upload`. It takes the flags of `package
build`. A publish of a Python package writes its lock file, and the compiler
vendors the dependencies. To put the dependencies in the package, add
`--vendor`. For a package whose `vendor/` you fill yourself, add `--no-lock`.

`--sign <KEY_FILE>` signs the archive that the command built, and sends the
signature with the upload. The key file is the same as for `package pack
--sign`. The command checks it before the build starts. Without `--sign`,
the upload has no signature, and a server that requires signatures refuses
it with `403 signature_required`.

### `package upload <FILE> [--signature <SIG_FILE>]`

Sends a `.cloacina` archive as a multipart POST to
`/v1/tenants/<tenant>/workflows`. It needs a server and an API key (profile
or flags). Exit codes: 1 (user error), 2 (network), 4 (authentication), 5
(the server refused).

When `<FILE>.sig` exists (from `package pack --sign`), the command sends it
with the archive as the `signature` field. `--signature <SIG_FILE>` sends a
different signature file. The command refuses a signature file that does
not match the bytes of `<FILE>`, before the upload (exit 1). With no
signature file, the upload has no signature.

The server checks each signature that it gets. It refuses the upload when
the check fails: `untrusted_signer`, `signer_revoked`, `invalid_signature`,
`package_tampered`, `malformed_signature`. A server started with
`--require-signatures` also refuses an upload with no signature
(`signature_required`). See
[Require signed packages](../../how-to/service/require-signed-packages/#how-the-server-checks-an-upload).

The active version stays active until the build of the new one succeeds. A
failed build leaves the old version active; see `package versions`.

The server records who uploaded the package. At each execution start, the
server holds the executions of the package to the
[priority](../../explanation/priority/#the-limit-of-a-publisher-and-of-a-creator)
limit of that principal. When the limit is not 0, the answer has a
`priority_notice`. `package upload` and `package publish` print it on stderr
as `warning: …`.

### `package list [--filter <SUBSTRING>] [--needs-new-build [--all-tenants]]`

`GET /v1/tenants/<tenant>/workflows`. The command applies `--filter` on the
client, as a substring match on the package name.

`--needs-new-build` shows only the packages that need a new publish. Each is
a Rust package built for a plugin interface that the release of the server
does not load. A rebuild from its kept source still has the old interface. Each row names these things:

- The version.
- The interface of the build (`BUILT FOR`).
- The interface that the release loads (`LOADS`).
- The step to take.

With `--all-tenants`, the list covers every tenant, from
`GET /v1/packages/needs-new-build` (platform admin key). See
[Upgrade across a plugin interface change](../../how-to/constructors/consume-a-provider/#after-a-release-that-changes-the-plugin-interface).

### `package inspect <ID>`

`GET /v1/tenants/<tenant>/workflows/<id>`. Prints one object in the format of
`--output`.

### `package versions <NAME>`

`GET /v1/tenants/<tenant>/workflows/<name>/versions`. Lists each stored
version of a package, newest upload first. The `STATE` column has one of
these values:

- `active`
- `pending`
- `building`
- `failed`
- `superseded`: it was active before.
- `skipped`: a newer version replaced it before its build or during its
  build. The server did not build it.
- `abandoned`: a newer version replaced it after its build failed.

The `BUILD` column shows the build status from the server. `--output json`
prints the raw rows. The `build_error` of a `skipped` row gives the reason.
A row with a `build_error` has a `reason:` line under it: the error of a
failed build, or the reason the server refused the version at load (for
example a computation graph that does not load). A refused version has build
status `failed` and stays out of service.

### `package activate <NAME> <VERSION>`

`POST /v1/tenants/<tenant>/workflows/<name>/versions/<version>/activate`.
Makes an earlier built version the active one, with no rebuild. Use it to go
back after a bad release. Running executions stay on the version that they
started with. Exit code 5 when the version does not exist or has no build.

```bash
cloacinactl package versions etl_daily
cloacinactl package activate etl_daily 1.2.0
```

### `package delete <ID> [--force]`

Finds the package with `GET /v1/tenants/<tenant>/workflows/<id>`, then sends
`DELETE /v1/tenants/<tenant>/workflows/<name>/<version>`. It asks for a
confirmation, unless you give `--force`.

## `constructor`

Packs a `#[constructor]` **provider** crate into a `.cloacina` provider
archive. Providers are the plugin crates that `constructor!(from =
"provider@version", ...)` nodes use. Local only: it builds with cargo and
does not contact the server.

### `constructor package <CRATE-DIR>`

```text
cloacinactl constructor package <CRATE-DIR> [--out <PATH>]
    [--sign-key <FILE>] [--manifest-bin <NAME>] [--debug] [--native]
```

| Flag | Default | Description |
|---|---|---|
| `--out <PATH>` | `<name>-<version>.cloacina` in the current folder | Output archive path. |
| `--sign-key <FILE>` | (none) | Ed25519 secret key (32 raw bytes) that signs the provider archive (`package.sig`). This signing is not the same as `--sign` of a workflow package, which takes a PKCS#8 PEM key file and writes a `.sig` file. |
| `--manifest-bin <NAME>` | `emit_manifest` | The `[[bin]]` of the provider crate that prints the provider manifest JSON. |
| `--debug` | off | Build the component in the debug profile. The default is release. |
| `--native` | off | Pack a **native host cdylib** provider in place of a sandboxed wasm32-wasip2 component. Native providers run in the process with full trust and no sandbox: the capability grants are advice only, not limits. The crate must declare a `native` cargo feature, and fidius-core and fidius-macro host dependencies. The command prints the trust tier on stderr. |

## `workflow`

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `workflow list [--package <FILTER>]` | `GET /v1/tenants/<tenant>/workflows` | The command applies `--package` on the client, as a substring match on the package name. |
| `workflow inspect <NAME>` | `GET /v1/tenants/<tenant>/workflows/<name>` | Full workflow metadata: tasks, dependencies, trigger rules, schedules. |
| `workflow run <NAME> [--context <SOURCE>] [--priority <0-10>]` | `POST /v1/tenants/<tenant>/workflows/<name>/execute` | `--context` takes the path of a JSON file, or `-` for stdin. The default is `{}`. The command checks the JSON before it sends it. `--priority` asks for a workflow [priority](../../explanation/priority/) for this execution: 0 is the highest, 10 the lowest. With none, the execution gets the priority that the workflow declares, or 5. The server lowers a priority above the limit of the key to that limit, and the command prints `warning: priority N was asked for and priority M was given …` on stderr. The command prints the execution ID. |

## `execution`

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `execution list [--workflow <F>] [--status <S>] [--limit <N>] [--offset <N>]` | `GET /v1/tenants/<tenant>/executions?status=…&workflow=…&limit=…&offset=…` | Default limit: 50, server maximum 1000. Default offset: 0. `--status` and `--workflow` become the server query parameters of the same names. |
| `execution status <ID>` | `GET /v1/tenants/<tenant>/executions/<id>` | The current state of one execution. |
| `execution cancel <ID>` | `POST /v1/tenants/<tenant>/executions/<id>/cancel` | Cancels an execution. Its waiting tasks do not start. The server tells the agents of its running tasks to stop them. The server does not change an execution that has ended: the answer has `cancelled: false`. It needs a `write` or `admin` key. CLOACINA-T-1166. |
| `execution events <ID> [--since <DURATION>] [--follow]` | `GET /v1/tenants/<tenant>/executions/<id>/events?since=<dur>` | `--follow` shows live events over the WebSocket delivery of the server, until you stop it. You cannot use `--since` with `--follow`. For the history, use `--since` with no `--follow`. |
| `execution output <ID> <TASK_ID> [--attempt <N>]` | `GET /v1/tenants/<tenant>/executions/<id>/tasks/<task_id>/output?attempt=<n>` | The end of what each attempt of the task wrote on stdout and stderr. The server keeps it for tasks that ran in the worker process of an agent. `TASK_ID` is the `id` of the task in the task list of the execution. The table format prints a header line for each attempt, and the text as it is. `-o json` gives the answer of the route. See [The end of a task's output](../../how-to/service/find-a-tasks-logs/#the-end-of-the-output-of-a-task). |

## `instance`

An instance binds parameter values to a workflow under a name, with an
optional cron schedule.

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `instance create <WORKFLOW> <INSTANCE> [--param <KEY=VALUE>]… [--params <FILE>] [--cron <EXPR>] [--timezone <TZ>] [--catchup <POLICY>] [--max-active-runs <N>] [--priority <N>] [--disabled]` | `POST /v1/tenants/<tenant>/workflows/<workflow>/instances` | The instance name is unique for each workflow. The command reads a `--param` value as JSON when it parses (`count=5` is the number 5), else as a string. `--params` reads a JSON object file (`-` for stdin); `--param` wins on a conflict. Without `--cron`, the instance never fires by itself. `--timezone` is an IANA time zone (default UTC). `--catchup` is `skip` (default) or `run_all`. `--max-active-runs` (1 or more) is the most active executions of the schedule. `--catchup` and `--max-active-runs` need `--cron`. `--priority` (0 to 10) is the workflow priority of each fire, held to your limit at the fire. `--disabled` makes the schedule disabled. |
| `instance list <WORKFLOW> [--limit <N>] [--offset <N>]` | `GET /v1/tenants/<tenant>/workflows/<workflow>/instances?limit=…&offset=…` | Default limit: 100. |
| `instance inspect <WORKFLOW> <INSTANCE>` | `GET /v1/tenants/<tenant>/workflows/<workflow>/instances/<instance>` | One instance. |
| `instance delete <WORKFLOW> <INSTANCE>` | `DELETE /v1/tenants/<tenant>/workflows/<workflow>/instances/<instance>` | Running executions continue. |

## `graph`

`graph` is the noun that inspects computation graphs. A graph is the unit of
scheduling. A reactor is a trigger node in a graph. The `reactor` noun below
is only for a manual fire by an operator.

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `graph list` | `GET /v1/health/graphs` | Lists the loaded graphs with their health and the pause state of the reactor. |
| `graph status <NAME>` | `GET /v1/health/graphs/<name>` | The health, the accumulators and the reactor pause state of one graph. |
| `graph accumulators` | `GET /v1/health/accumulators` | Lists the accumulators of all graphs. |

## `reactor`

Manual fire of a reactor that the graph scheduler of the server loaded. The
server converts the typed JSON inputs to the boundary encoding, so you never
write raw boundary bytes.

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `reactor force-fire <NAME>` | `POST /v1/health/reactors/<name>/fire` | Fires the reactor with its **current** cache, with no new input (`mode: force_fire`). |
| `reactor fire <NAME> --input <SOURCE>=<JSON>` | `POST /v1/health/reactors/<name>/fire` | Replaces the cache of the reactor with typed inputs, then fires it (`mode: fire_with`). `--input` is repeatable and **required**. Each one is `source=<json>`. The command reads the value as JSON, or as a JSON string if it is not valid JSON (so `--input note=hello` works with no quotes). Full replace only, no partial merge. Example: `reactor fire pricing_reactor --input prices='{"sym":"ABC","px":12.5}'`. |

## `accumulator`

Manual inject into an accumulator that the graph scheduler of the server
loaded. It is the front-door equivalent of `reactor fire`. The server
converts the typed JSON event to the boundary encoding.

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `accumulator inject <NAME> --event <JSON>` | `POST /v1/health/accumulators/<name>/inject` | Pushes one typed event into a running accumulator. The command reads `--event` as JSON, or as a JSON string if it is not valid JSON (so `--event hello` works with no quotes). Example: `accumulator inject orderbook --event '{"sym":"ABC","px":12.5}'`. |

## `tenant` (admin)

Needs a key with the admin role.

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `tenant create <NAME> [--description <STR>] [--password <PW>]` | `POST /v1/tenants` | Makes a new Postgres schema for the tenant. `--password` sets the database password of the tenant. With none, the server makes one. The server **never returns** the password. |
| `tenant list` | `GET /v1/tenants` | Lists the schema names of the tenants. |
| `tenant pool list <TENANT>` | `GET /v1/tenants/<tenant>/pools` | Lists the [agent pools](../../explanation/service/execution-agent-fleet/#agent-pools) of the tenant. Every tenant has `default`. |
| `tenant pool get <TENANT> <POOL>` | `GET /v1/tenants/<tenant>/pools/<pool>` | One pool: its settings, the agent count that the server keeps, and the live agents. |
| `tenant pool set <TENANT> <POOL> [--cpu-request <Q>] [--memory-request <Q>] [--cpu-limit <Q>] [--memory-limit <Q>] [--max-concurrency <N>] [--image <IMAGE>] [--service-account <NAME>] [--service-account-annotation <KEY=VALUE>]... [--pod-label <KEY=VALUE>]... [--pod-annotation <KEY=VALUE>]... [--automount-service-account-token <BOOL>] [--egress <CIDR[=PORTS]>]... [--agents <N>] [--min-agents <N>]` | `PUT /v1/tenants/<tenant>/pools/<pool>` | Makes the pool, or replaces its settings with exactly the given ones. A setting that you do not give goes back to the default of the server. `--egress` is `CIDR` or `CIDR=PORT[/PROTOCOL][,PORT...]` (`198.51.100.0/24=443,53/UDP`). `--agents` is the most agents of a pool other than `default` (`max_agents`). Such a pool needs it, and `default` refuses it. `--min-agents` is the fewest agents (`min_agents`, at most `--agents`). The pool scales between the two on its waiting work; `0` lets it scale to zero. With no `--min-agents`, the pool keeps `--agents` agents. `--file <PATH>` (`-` for stdin) sends a JSON object in place of the flags. |
| `tenant pool delete <TENANT> <POOL> [--force]` | `DELETE /v1/tenants/<tenant>/pools/<pool>` | Removes the pool. The server refuses while the pool has agents: run `set --agents 0` first, and wait. For `default`, it clears the settings. It asks for a confirmation, unless you give `--force`. |
| `tenant delete <NAME> [--force]` | `DELETE /v1/tenants/<name>` | Starts the 4 steps of the tenant delete: revoke the keys, remove the runner, remove the database cache, drop the schema. Each step writes an audit event. The server flag `--tenant-deletion-drain-timeout-s` (default 30 s) limits the drain step. After it, the server removes the runner. It asks for a confirmation, unless you give `--force`. |

## `audit` (admin)

Reads the [audit record](../../how-to/service/security/audit-record/): who did
what, when, in which tenant.

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `audit list [--action <ACTION>] [--actor <ACTOR>] [--since <TIME>] [--until <TIME>] [--limit <N>] [--cursor <ID>]` | `GET /v1/tenants/<tenant>/audit` | The tenant of the profile, newest first. Needs a tenant admin key. `--actor` matches a key ID, a key name or a login identity. Times are RFC 3339. Default limit: 50, maximum 200. When more rows exist, the command prints the `--cursor` value of the next page on stderr. |
| `audit list --all-tenants […]` | `GET /v1/audit` | All tenants and the platform actions. Needs a platform admin key. |

## `key`

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `key create <NAME> [--role <ROLE> \| --platform-admin] [--expires-at <TIME>] [--max-priority <N>]` | `POST /v1/auth/keys` | Roles: `admin`, `write`, `read`, `agent`. Default `read`. `--platform-admin` makes a platform admin key (no tenant, role `admin`, `is_admin = true`). You cannot use it with `--role`. `--expires-at` is an RFC 3339 time in the future. After it, the server refuses the key. Not set: the key does not expire. `--max-priority` (0 to 10) is the highest [priority](../../explanation/priority/#a-limit-on-a-key) that the key can set. Not set: the default of its role. Not on a `read` or `agent` key. **The table mode shows the plaintext key one time only.** The JSON mode returns it in the body with no warning. Save it: you cannot get it again. |
| `key set-priority <ID> (--max-priority <N> \| --clear)` | `PATCH /v1/tenants/<tenant>/keys/<id>` | Sets (0 to 10) or clears the highest priority that a key of the tenant can set. Needs an `admin` key of the tenant or a platform admin key. The limit cannot be better than the limit of the caller (`403`). Without `--tenant`, the tenant is `public`. |
| `key list` | `GET /v1/auth/keys` | Returns metadata only (ID, name, role, created_at, last_used_at, max_priority). No hashes, no plaintext. |
| `key revoke <ID> [--force]` | `DELETE /v1/auth/keys/<id>` | Revokes the key. It asks for a confirmation, unless you give `--force`. The server refuses to revoke the last live platform admin key (`409`). |

`key create --tenant <TENANT> <NAME> [--role <ROLE>]` calls
`POST /v1/tenants/<tenant>/keys` and makes a key of that tenant, with the
same body and roles. A platform admin key or an `admin` key of the tenant
can call it. Without `--tenant`, `key create` calls the **global**
`/v1/auth/keys` route. Only platform admin keys can use it, and it makes a
key of `public`. With `--tenant <TENANT>`, `key list` calls
`GET /v1/tenants/<tenant>/keys` and `key revoke <ID>` calls
`DELETE /v1/tenants/<tenant>/keys/<id>`: an `admin` key of the tenant or a
platform admin key can call them. Without `--tenant`, they use the global
routes, which only platform admin keys can use.

## `trigger`

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `trigger list [--limit <N>] [--offset <N>]` | `GET /v1/tenants/<tenant>/triggers?limit=…&offset=…` | The cron and custom-poll trigger schedules together. Default limit: 100, maximum 1000. |
| `trigger inspect <NAME>` | `GET /v1/tenants/<tenant>/triggers/<name>` | The metadata of one trigger and its recent executions. |
| `trigger pause <NAME>` | `POST /v1/tenants/<tenant>/triggers/<name>/pause` | Stops the trigger from firing. It does not disable or delete the trigger. Running executions continue. `<NAME>` is the trigger name, or the name of the workflow that it fires. |
| `trigger resume <NAME>` | `POST /v1/tenants/<tenant>/triggers/<name>/resume` | Starts a paused trigger again on its normal schedule. The trigger does not catch up the fires that it missed. |
| `trigger fire <NAME> [--event <JSON>]` | `POST /v1/tenants/<tenant>/triggers/<name>/fire` | Fires the trigger by hand, for every workflow that it fires. The server marks the executions as `manual`. `--event` is a payload that the server merges into the context of each workflow. The command reads it as JSON, or as a JSON string if it is not valid JSON. |

## `backfill`

A backfill runs a workflow one time for each fire time of a cron expression,
from a start to an end, oldest first. See
[Load History with a Backfill](../../how-to/service/load-history-with-a-backfill/).

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `backfill create <WORKFLOW> --start <TIME> --end <TIME> [--cron <EXPR>] [--timezone <TZ>] [--max-active-runs <N>] [--param <KEY=VALUE>]… [--params <FILE>] [--priority <N>]` | `POST /v1/tenants/<tenant>/workflows/<workflow>/backfills` | Times are RFC 3339. The range includes both ends. Without `--cron`: the cron schedule of the workflow, when it has exactly one. The default of `--max-active-runs` is 1. The command reads a `--param` value as JSON when it parses, else as a string. `--params` reads a JSON object file (`-` for stdin); `--param` wins on a conflict. `--priority` (0 to 10) is the workflow [priority](../../explanation/priority/#give-a-schedule-a-priority) of each execution, held to your limit when the execution starts. The command prints a priority above your limit as a warning. It prints the backfill with its ID. |
| `backfill create <WORKFLOW> --interval <TIME> […]` | same | One interval: `--interval` is its fire time. The same as `--start` and `--end` with that value. |
| `backfill list <WORKFLOW> [--limit <N>] [--offset <N>]` | `GET /v1/tenants/<tenant>/workflows/<workflow>/backfills?limit=…&offset=…` | Newest first, each with its progress. Default limit: 100, maximum 1000. |
| `backfill inspect <WORKFLOW> <ID>` | `GET /v1/tenants/<tenant>/workflows/<workflow>/backfills/<id>` | Status, progress (`total`, `completed`, `failed`, `running`, `remaining`, position) and the failed intervals. |
| `backfill cancel <WORKFLOW> <ID>` | `POST /v1/tenants/<tenant>/workflows/<workflow>/backfills/<id>/cancel` | No new interval gets an execution. Active executions continue to their end. |
| `backfill retry <WORKFLOW> <ID> [--max-active-runs <N>]` | `POST /v1/tenants/<tenant>/workflows/<workflow>/backfills/<id>/retry` | Makes a new backfill from the failed intervals of `<ID>`. Without `--max-active-runs`, it takes the limit of `<ID>`. Fails with `409` when `<ID>` has no failed interval. |

`create`, `cancel` and `retry` need a key with the `write` role. `list` and
`inspect` need `read`.

## `secret`

Encrypted [secrets](../../explanation/service/secrets/) of a tenant. These
commands need a tenant **admin** key, and the server must have
`CLOACINA_SECRET_KEK` (else the routes answer `503`). You never give a field
**value** on the command line. Each `--field`/`-f` names a value source; the
command refuses a literal `NAME=value`. Reads never show values. See
[Manage Secrets](../../how-to/service/manage-secrets/).

| Command | HTTP Endpoint | Notes |
|---|---|---|
| `secret create <NAME> -f <FIELD>…` | `POST /v1/tenants/<tenant>/secrets` | Each `-f`/`--field` (repeatable, required) reads its value from a file (`NAME=@path`), from stdin (`NAME=-`, one field only), or from a prompt (`NAME` or `NAME=?`). Returns metadata only. |
| `secret rotate <NAME> -f <FIELD>…` | `PUT /v1/tenants/<tenant>/secrets/<name>` | Replaces the full field map (the same `-f` sources as `create`). The next fire sees the new value. |
| `secret list` | `GET /v1/tenants/<tenant>/secrets` | Metadata only: names, field names, timestamps. Never values. |
| `secret get <NAME>` | `GET /v1/tenants/<tenant>/secrets/<name>` | The metadata of one secret. Never values. |
| `secret delete <NAME> [--force]` | `DELETE /v1/tenants/<tenant>/secrets/<name>` | It asks for a confirmation, unless you give `--force`. |

---

# Singleton Commands

## `trusted-key`

The keys that a tenant trusts for [package signing](../../how-to/service/security/package-signing/).
When the server has `--require-signatures`, an upload to the tenant passes
when its signer is a live trusted key of the tenant. These commands need a
tenant **admin** key. A platform admin key names the tenant with `--tenant`.

| Command | Maps to | Notes |
|---|---|---|
| `trusted-key add --pem-file <PATH> [--name <NAME>]` | `POST /v1/tenants/<tenant>/trusted-keys` | Adds the Ed25519 public key of a PEM file (`-----BEGIN PUBLIC KEY-----`). Prints the `id` and the `fingerprint` of the key. |
| `trusted-key add --public-key <HEX> [--name <NAME>]` | `POST /v1/tenants/<tenant>/trusted-keys` | Adds the raw 32-byte public key, as 64 hexadecimal characters. Give exactly one of `--pem-file` and `--public-key`. |
| `trusted-key list` | `GET /v1/tenants/<tenant>/trusted-keys` | The keys of the tenant, oldest first. A revoked key stays in the list, with `revoked: true`. |
| `trusted-key revoke <ID> [--force]` | `DELETE /v1/tenants/<tenant>/trusted-keys/<id>` | It asks for a confirmation, unless you give `--force`. You cannot add a revoked key again. |

## `status`

```text
cloacinactl status
```

Runs `daemon status`, then `server status`, then `compiler status`, and
prints the three parts. Each part runs, also when a part before it fails.

The exit code is 0 when the server and the compiler are healthy. Else it is
2. A part is not healthy when it has no URL, does not answer, or answers with
an error status. The error on stderr names the parts
that are not healthy. A daemon that does not run does not change the exit
code.

## `config`

Manages the local config file `~/.cloacina/config.toml`.

### `config get <KEY>` / `config set <KEY> <VALUE>` / `config list`

A key is a dotted path. `set` keeps the types: integers stay integers,
booleans stay booleans, and arrays take comma-separated values. `set` makes
the config file if it does not exist.

### Profile management

```text
cloacinactl config profile set <NAME> <SERVER_URL> --api-key <KEY> [--tenant <TENANT>] [--default]
cloacinactl config profile list
cloacinactl config profile use <NAME>
cloacinactl config profile delete <NAME>
```

`profile set` adds or replaces a profile. `--api-key` takes the
[API key schemes](#api-key-schemes). `--tenant` stores a tenant in the
profile. `--default` also makes it the default profile. `profile list` shows
the name, the server URL, the tenant (`-` for none) and the key of each
profile, and marks the default profile with `*`. `profile delete` clears
`default_profile` when it deletes the default profile.

Profiles are under `[profiles.<name>]`. The `default_profile` field selects
the profile to use when there is no `--profile`. See
[Profile resolution](#profile-resolution).

## `admin`

### `admin cleanup-events [--database-url <URL>] [--older-than <DUR>] [--dry-run] [--tenant <NAME>]`

Deletes execution event records older than the given age. The duration
combines `d`, `h`, `m` and `s` (for example `90d`, `7d12h`, `1d2h30m45s`), in
any case. It must be more than zero. The default is `90d`.

`--dry-run` reports what the command would delete, and deletes nothing.

`--tenant <NAME>` (the global flag) cleans the events of that tenant's schema
only. The command opens the schema as the server does: with the tenant's
server role (`<NAME>$server`), so it reaches no other schema. It needs
PostgreSQL and the admin database URL. With no `--tenant`, or with
`--tenant public`, the command cleans the default schema. To clean each
tenant, run the command once for each tenant.

## `completions`

```text
cloacinactl completions <SHELL>
```

Prints a shell completion script to stdout. Shells: `bash`, `zsh`, `fish`,
`powershell`. Write it to the completion folder of your shell, or source it
from your rc file.

---

# Configuration File

The file is `~/.cloacina/config.toml` (or `<home>/config.toml` with
`--home`). It is optional, and all fields have defaults. The parser
**refuses unknown fields** (`deny_unknown_fields`).

:::caution
A parse error stops each `cloacinactl` command that reads the file. One
unknown key is a parse error. The command writes the file, the key and the
line to stderr and exits with code 1. `config set` and
`config profile set|use|delete` do not change a file that they cannot read.
Fix the file by hand, then run the command again. A running daemon that gets
`SIGHUP` with a bad file logs the error and keeps its settings.
:::

```toml
# Top level

# Database URL of the commands that need it (admin, server start, compiler start).
database_url = "sqlite:///path/to/cloacina.db"

# The profile to use when there is no --profile.
default_profile = "prod"

# Profiles: a server and an API key each, and an optional tenant.
[profiles.prod]
server = "https://api.example.com"
api_key = "env:CLOACINA_API_KEY"   # or "raw-key", "file:/path"
# tenant = "acme"                  # the tenant when there is no --tenant

[profiles.staging]
server = "https://staging.example.com"
api_key = "file:/etc/cloacina/staging-key"

# Daemon settings.
[daemon]
poll_interval_ms = 500              # Periodic reconcile and cron poll interval;
                                    # `daemon start --poll-interval` wins
log_level = "info"                  # Log level or RUST_LOG filter; RUST_LOG
                                    # and `-v`/`--verbose` win
shutdown_timeout_s = 30             # Graceful drain time of a stop
watcher_debounce_ms = 500           # Debounce of the filesystem watcher
trigger_poll_interval_ms = 1000     # Base interval of custom-poll triggers
# cron_max_catchup = 100            # Most missed fires of one claim of a
                                    # run_all cron schedule; not set: the
                                    # default of the runner (100)
cron_recovery_interval_s = 300      # Interval of the cron recovery sweeper
cron_lost_threshold_min = 10        # Minutes before cron recovery treats a
                                    # started execution as lost

# Compiler settings. The `compiler status` and `compiler health` probes use
# `local_addr`. `compiler start` forwards the other keys.
[compiler]
local_addr = "127.0.0.1:9000"
# Optional. `compiler start` does not forward a key that is not set: the
# default of the compiler applies.
# max_unpacked_bytes = 524288000
# python_platforms = ["aarch64-linux", "x86_64-linux"]
# python_version = "3.11"
# python_index_url = "https://pypi.example.com/simple"   # sent as a variable
# python_wheel_dir = "/opt/wheels"
# python_uv_cache_dir = "/var/cache/uv"
# python_offline = false
# uv = "uv"
# tenant_schema = "team_a"
# build_target = "x86_64-linux"
# build_target_package = "etl"
# cargo_flags = ["--locked"]                # or cargo_flags_replace, not both
# cargo_target_dir = "/var/cache/cargo-target"
# vendor_dir = "/opt/cargo-home"
# dev_workspace = "/workspace"
# build_rlimit_cpu = 600
# build_rlimit_mem = "4G"
# build_rlimit_files = 1024
# build_rlimit_procs = 256
# log_retention_days = 14

# More package folders for the daemon (~ expansion supported).
[watch]
directories = ["~/my-workflows", "/opt/cloacina/packages"]

# Server settings that `cloacinactl server start` reads.
[server]
# Optional. `server start` does not forward a key that is not set: the
# default of the server applies.
# default_executor = "fleet"        # "fleet", or "default" (in process) with single_trust
# single_trust = false              # true: tenant code runs in the server process
# database_wait_timeout_s = 60
# run_history_retention_days = 30   # 0 keeps the execution history for ever
# outbox_acked_retention_s = 3600
# retention_interval_s = 300
# task_output_max_bytes = 262144
# task_output_retention_days = 30
# fleet_task_timeout_s = 300
# fleet_task_timeout_max_s = 86400
# alert_webhook_url = "https://alerts.example.com/hook"
# alert_webhook_events = ["failed"]
# alert_webhook_timeout_s = 10
# alert_webhook_max_attempts = 8
# public_base_url = "https://cloacina.example.com"
# task_log_url_template = "https://logs.example.com/?run={execution_id}"
# verification_org_id = "6f1c2a7e-3b9d-4c55-9e0a-2d4b8f1e7a60"
# reconcile_interval_s = 30
# tenant_runner_cache_size = 256
# tenant_deletion_drain_timeout_s = 30
# log_retention_days = 14
# log_format = "json"
# agent_heartbeat_interval_s = 15
# agent_liveness_misses = 3
# fleet_artifact_fetch_wait_s = 300
# fleet_graph_firings = "inline"
# fleet_poll_timeout_s = 30
# priority_aging_interval_s = 120
# context_warn_bytes = 1048576
# context_max_bytes = 16777216
# cors_allowed_origins = ["https://ops.example.com"]
# cors_allowed_methods = ["GET", "POST", "DELETE", "OPTIONS"]
# cors_allowed_headers = ["authorization", "content-type"]
# max_package_bytes = 104857600
# max_unpacked_bytes = 524288000
# agent_key_lifetime_days = 30
# agent_key_rotate_days = 10
```

## Profile Resolution

The server settings resolve in this order (ADR-0003 §3), highest first:

1. The `--server` and `--api-key` flags of the command.
2. The profile of `--profile <name>`.
3. The profile of `default_profile`.
4. An error: "no server/key configured."

The tenant resolves in the same order: `--tenant`, then the `tenant` of the
profile. With neither, the tenant is `public`.

In a profile, the API key has one of the schemes `raw`, `env:`, `file:` or
`keyring:`. See [API Key Schemes](#api-key-schemes).

---

# File Locations

The `~/.cloacina/` folder (or the folder of `--home`) holds:

```text
~/.cloacina/
├── config.toml                     # Configuration file
├── cloacina.db                     # SQLite database (daemon)
├── bootstrap-key                   # Bootstrap platform admin key of the server, mode 0600
├── daemon.sock                     # Health socket of the daemon (Unix domain socket)
├── daemon.pid                      # PID file of the daemon (used by `daemon stop`)
├── server.pid                      # PID file of the server
├── compiler.pid                    # PID file of the compiler
├── packages/                       # Default watch folder of the daemon
│   └── *.cloacina                  # Packages that the daemon finds
└── logs/
    ├── cloacina.<date>.log         # Daemon logs (JSON, a new file each day)
    ├── cloacina-server.<date>.log  # Server logs (JSON, a new file each day)
    └── compiler.<date>.log         # Compiler logs (a new file each day)
```

# See Also

- [HTTP API Reference](../http-api/): the endpoints of the server that `cloacinactl server start` starts.
- [Configuration Reference](../configuration/): the setters of `DefaultRunnerConfig`.
- [Environment Variables Reference](../environment-variables/): all environment variables.
- [Server Flags](../server-flags/): every flag of `cloacina-server`, generated from the code.
- [Cron Scheduling Architecture](../../explanation/engine/cron-scheduling/): how the daemon handles cron schedules.
- [The reconciler](../../explanation/service/reconciler-pipeline/): what the reconciler of the daemon does with a new package.
